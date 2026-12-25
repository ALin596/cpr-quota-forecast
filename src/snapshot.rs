//! 后台维护和手动同步串行写入，页面只读取已完成的整轮预测数据
use crate::{history::Cache, host};
use gateway_plugin_sdk::{PluginFault, call::data::QuotaFactsQuery, client::HostClient};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::RwLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

#[derive(PartialEq)]
pub enum Mode {
    Scheduled,
    Manual,
    Rebuild,
    AfterRefresh,
}

#[derive(Default)]
pub struct Forecast {
    cache: Mutex<Cache>,
    published: RwLock<Published>,
}

#[derive(Default)]
struct Published {
    snapshot: Value,
    error: Option<String>,
    warning: Option<String>,
    last_run: i64,
    restored: bool,
    progress: Option<(usize, usize)>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

impl Forecast {
    pub fn view(&self, since: Option<i64>) -> Value {
        let current = self.published.read().unwrap();
        let running = self.cache.try_lock().is_err();
        let mut response = json!({
            "running": running,
            "progress": current.progress,
            "error": current.error,
            "warning": current.warning
        });
        if since != current.snapshot["now"].as_i64() {
            response["snapshot"] = current.snapshot.clone();
        }
        response
    }

    pub async fn update(&self, host: &HostClient, mode: Mode) -> Result<(), PluginFault> {
        // 只在调度到期时占用同步锁，避免空闲维护检查拦截手动同步。
        let mut restore_only = false;
        if mode == Mode::Scheduled {
            let (settings, _) = host::read(host, "settings").await?;
            let interval = settings["interval"].as_i64().unwrap_or(5);
            let state = self.published.read().unwrap();
            restore_only = interval == 0;
            if (restore_only && state.restored)
                || (interval > 0 && now_ms() - state.last_run < interval * 60_000)
            {
                return Ok(());
            }
        }
        // 普通同步复用在途任务。重建和已刷新上游的请求必须在旧任务之后重新读取。
        let mut cache = match self.cache.try_lock() {
            Ok(guard) => guard,
            Err(_) if matches!(mode, Mode::Manual | Mode::Scheduled) => return Ok(()),
            Err(_) => self.cache.lock().await,
        };
        self.published.write().unwrap().progress = None;
        let result = self
            .run(host, &mut cache, mode == Mode::Rebuild, restore_only)
            .await;
        if let Err(error) = &result {
            let mut state = self.published.write().unwrap();
            state.error = Some(error.message.clone());
            state.progress = None;
        }
        result
    }

    async fn run(
        &self,
        host: &HostClient,
        cache: &mut Cache,
        rebuild: bool,
        restore_only: bool,
    ) -> Result<(), PluginFault> {
        let started = Instant::now();
        let (head, version) = host::read(host, "snapshot").await?;
        let cold = !self.published.read().unwrap().restored;
        if cold && version.is_some() && !rebuild {
            let restored = restore(host, &head).await?;
            let mut state = self.published.write().unwrap();
            state.snapshot = restored;
            state.restored = true;
            if restore_only {
                return Ok(());
            }
        }
        let accounts = host::accounts(host).await?;
        if cold && version.is_none() && !rebuild {
            let restored = legacy(host, &accounts).await?;
            let mut state = self.published.write().unwrap();
            state.snapshot = restored;
            state.restored = true;
            if restore_only {
                return Ok(());
            }
        }
        let now = now_ms();
        let previous = self.previous_windows();
        for account in &accounts {
            let prior = cache
                .plans
                .insert(account.id.clone(), account.plan_type.clone());
            if prior.is_some_and(|plan| plan != account.plan_type) {
                cache.invalidate(&account.id);
            }
        }
        let mut snapshot = cache.sync(host, now, rebuild).await?;
        let mut rows = Vec::with_capacity(accounts.len());
        for batch in accounts.chunks(4) {
            self.published.write().unwrap().progress = Some((rows.len(), accounts.len()));
            let read = async |index: usize| {
                let Some(account) = batch.get(index) else {
                    return Ok(None);
                };
                let quota = host
                    .quota_details(QuotaFactsQuery {
                        account_id: account.id.clone(),
                    })
                    .await?;
                let history = cache.account(&account.id);
                let mut row = history.report(host, quota, now).await?;
                row.as_object_mut()
                    .unwrap()
                    .extend(json!(account).as_object().unwrap().clone());
                // 同一套餐已见过的窗口暂时缺失时，不能按单窗口放大余额。
                let old = previous.get(&(account.id.clone(), account.plan_type.clone()));
                for (i, key) in ["short", "week"].iter().enumerate() {
                    row[format!("{key}Expected")] =
                        json!(!row[*key].is_null() || old.is_some_and(|flags| flags[i]));
                }
                Ok::<_, PluginFault>(Some(row))
            };
            let (a, b, c, d) = tokio::try_join!(read(0), read(1), read(2), read(3))?;
            rows.extend([a, b, c, d].into_iter().flatten());
        }
        snapshot["accounts"] = Value::Array(rows);
        let warning = persist(host, &snapshot, &head, version)
            .await
            .err()
            .map(|e| e.message);
        let fields = json!({
            "records": snapshot["records"],
            "elapsed_ms": started.elapsed().as_millis(),
            "as_of_ms": now,
            "persisted": warning.is_none()
        });
        *self.published.write().unwrap() = Published {
            snapshot,
            error: None,
            warning,
            last_run: now,
            restored: true,
            progress: None,
        };
        host.call(
            "host.log",
            json!({"event":"quota_forecast.sync","level":"info","fields":fields}),
            vec![],
        )
        .await
        .map_err(|e| e.into_plugin_fault())?;
        Ok(())
    }

    fn previous_windows(&self) -> HashMap<(String, Option<String>), [bool; 2]> {
        let state = self.published.read().unwrap();
        let mut windows = HashMap::new();
        if let Some(rows) = state.snapshot["accounts"].as_array() {
            for row in rows {
                let key = (
                    row["id"].as_str().unwrap().to_owned(),
                    row["planType"].as_str().map(str::to_owned),
                );
                windows.insert(
                    key,
                    ["short", "week"]
                        .map(|w| !row[w].is_null() || row[format!("{w}Expected")] == true),
                );
            }
        }
        windows
    }
}

// 两组分片交替写入。所有分片成功后再切换索引，中途退出仍能读取上一轮。
async fn persist(
    host: &HostClient,
    snapshot: &Value,
    head: &Value,
    version: Option<u64>,
) -> Result<(), PluginFault> {
    let slot = u8::from(head["slot"] != 1);
    let encoded = snapshot.to_string();
    let mut rest = encoded.as_str();
    let mut count = 0;
    while !rest.is_empty() {
        // JSON 字符串二次转义最多翻倍，给 256 KiB 的单条限制留出封装空间。
        let end = rest.floor_char_boundary(120_000);
        let key = format!("data-{slot}-{count}");
        let (_, old) = host::read(host, &key).await?;
        host::save(host, &key, json!({"data":&rest[..end]}), old).await?;
        rest = &rest[end..];
        count += 1;
    }
    host::save(
        host,
        "snapshot",
        json!({"slot":slot,"count":count,"now":snapshot["now"]}),
        version,
    )
    .await?;
    Ok(())
}

async fn restore(host: &HostClient, head: &Value) -> Result<Value, PluginFault> {
    let slot = &head["slot"];
    let mut encoded = String::new();
    for index in 0..head["count"]
        .as_u64()
        .ok_or_else(|| host::invalid("快照索引无效"))?
    {
        let (chunk, _) = host::read(host, &format!("data-{slot}-{index}")).await?;
        encoded.push_str(
            chunk["data"]
                .as_str()
                .ok_or_else(|| host::invalid("快照分片缺失"))?,
        );
    }
    serde_json::from_str(&encoded).map_err(|_| host::invalid("快照内容无效"))
}

// 旧版逐账号写入，仅在全部账号属于同一轮、套餐也一致时恢复预测。
async fn legacy(host: &HostClient, accounts: &[host::Account]) -> Result<Value, PluginFault> {
    let mut rows = Vec::new();
    let mut now = None;
    for account in accounts {
        let (mut row, _) = host::read(host, &format!("account-{}", account.id)).await?;
        let Some(at) = row["asOf"].as_i64() else {
            return Ok(Value::Null);
        };
        if row["schema"] != 4
            || row["plan"] != json!(account.plan_type)
            || now.is_some_and(|t| t != at)
        {
            return Ok(Value::Null);
        }
        now = Some(at);
        row.as_object_mut()
            .unwrap()
            .extend(json!(account).as_object().unwrap().clone());
        rows.push(row);
    }
    Ok(match now {
        Some(at) => json!({"now":at,"accounts":rows}),
        None => Value::Null,
    })
}
