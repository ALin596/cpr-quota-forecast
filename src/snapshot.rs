//! 后台维护和手动同步串行写入，页面只读取已完成的整轮预测数据
use crate::{
    history::{AccountMemory, Cache},
    host,
};
use gateway_plugin_sdk::{PluginFault, call::data::QuotaFactsQuery, client::HostClient};
use serde::{Deserialize, Serialize};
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

// 快照索引只在全部分片写入后切换，页面和下轮校准基准始终属于同一轮
const SNAPSHOT_FORMAT: u64 = 6;

#[derive(Default, Serialize, Deserialize)]
struct Snapshot {
    view: Value,
    memory: HashMap<String, AccountMemory>,
}

#[derive(Default)]
struct Published {
    snapshot: Snapshot,
    error: Option<String>,
    warning: Option<String>,
    alert_error: Option<String>,
    last_run: i64,
    restored: bool,
    progress: Option<(usize, usize)>,
}

pub fn now_ms() -> i64 {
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
            "warning": current.warning,
            "alertError": current.alert_error
        });
        if since != current.snapshot.view["now"].as_i64() {
            response["snapshot"] = current.snapshot.view.clone();
        }
        response
    }

    pub fn balance(&self, usable: &[&host::Account], now: i64) -> crate::forecast::Balance {
        crate::forecast::summarize(&self.published.read().unwrap().snapshot.view, usable, now)
    }

    pub fn predict(
        &self,
        settings: &host::Settings,
    ) -> Result<crate::forecast::Prediction, PluginFault> {
        let state = self.published.read().unwrap();
        if state.snapshot.view.is_null() {
            return Err(host::invalid("暂无完整快照，请同步数据"));
        }
        crate::forecast::calculate(&state.snapshot.view, settings)
    }

    pub async fn update(
        &self,
        host: &HostClient,
        mode: Mode,
        directory: &tokio::sync::OnceCell<Vec<host::Account>>,
        config: &crate::settings::Config,
    ) -> Result<(), PluginFault> {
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
            .run(
                host,
                &mut cache,
                mode == Mode::Rebuild,
                restore_only,
                directory,
            )
            .await;
        if let Err(error) = &result {
            let mut state = self.published.write().unwrap();
            state.error = Some(error.message.clone());
            state.progress = None;
        } else if !restore_only {
            // 手动和后台同步共用这把锁，只有真正发布新数据才触发判断，恢复旧快照时跳过
            if let Err(error) = crate::alerts::check(host, config, self).await {
                self.published.write().unwrap().alert_error = Some(error.message);
            }
        }
        result
    }

    async fn run(
        &self,
        host: &HostClient,
        cache: &mut Cache,
        rebuild: bool,
        restore_only: bool,
        directory: &tokio::sync::OnceCell<Vec<host::Account>>,
    ) -> Result<(), PluginFault> {
        let started = Instant::now();
        let (head, version) = host::read(host, "snapshot").await?;
        let cold = !self.published.read().unwrap().restored;
        if cold {
            let restored = match head["format"].as_u64() {
                Some(SNAPSHOT_FORMAT) => restore(host, &head).await?,
                // 第 5 版快照缺少账号状态，只继承满额基准，等待同步后再展示供给
                Some(5) => Snapshot {
                    memory: restore(host, &head).await?.memory,
                    view: Value::Null,
                },
                _ => Snapshot::default(),
            };
            let mut state = self.published.write().unwrap();
            state.snapshot = restored;
            state.restored = true;
        }
        if restore_only {
            return Ok(());
        }
        let accounts = directory.get_or_try_init(|| host::accounts(host)).await?;
        // 先收齐宿主已有的额度读数，再确定费用扫描截止时间。全量扫描期间新到的读数留给下一轮。
        let mut observations = Vec::with_capacity(accounts.len());
        for batch in accounts.chunks(4) {
            let read = async |index: usize| {
                let Some(account) = batch.get(index) else {
                    return Ok(None);
                };
                let quota = host
                    .quota_details(QuotaFactsQuery {
                        account_id: account.id.clone(),
                    })
                    .await?;
                Ok::<_, PluginFault>(Some((account, quota)))
            };
            let (a, b, c, d) = tokio::try_join!(read(0), read(1), read(2), read(3))?;
            observations.extend([a, b, c, d].into_iter().flatten());
        }
        let now = now_ms();
        let mut snapshot = Snapshot {
            view: cache.sync(host, now, rebuild).await?,
            memory: HashMap::with_capacity(accounts.len()),
        };
        let mut rows = Vec::with_capacity(accounts.len());
        for batch in observations.chunks(4) {
            self.published.write().unwrap().progress = Some((rows.len(), accounts.len()));
            let read = async |index: usize| {
                let Some((account, quota)) = batch.get(index) else {
                    return Ok(None);
                };
                let history = cache.account(&account.id);
                let mut memory = AccountMemory::for_plan(
                    self.published
                        .read()
                        .unwrap()
                        .snapshot
                        .memory
                        .get(&account.id),
                    account.plan_type.as_deref(),
                );
                let mut row = history.report(host, quota, now, &mut memory).await?;
                row.as_object_mut()
                    .unwrap()
                    .extend(json!(account).as_object().unwrap().clone());
                Ok::<_, PluginFault>(Some((account.id.clone(), row, memory)))
            };
            let (a, b, c, d) = tokio::try_join!(read(0), read(1), read(2), read(3))?;
            for (id, row, memory) in [a, b, c, d].into_iter().flatten() {
                snapshot.memory.insert(id, memory);
                rows.push(row);
            }
        }
        snapshot.view["accounts"] = Value::Array(rows);
        let warning = persist(host, &snapshot, &head, version)
            .await
            .err()
            .map(|e| e.message);
        let fields = json!({
            "records": snapshot.view["records"],
            "elapsed_ms": started.elapsed().as_millis(),
            "as_of_ms": now,
            "persisted": warning.is_none()
        });
        *self.published.write().unwrap() = Published {
            snapshot,
            error: None,
            alert_error: None,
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
}

// 两组分片交替写入。所有分片成功后再切换索引，中途退出仍能读取上一轮。
async fn persist(
    host: &HostClient,
    snapshot: &Snapshot,
    head: &Value,
    version: Option<u64>,
) -> Result<(), PluginFault> {
    let slot = u8::from(head["slot"] != 1);
    let encoded = serde_json::to_string(snapshot).map_err(|_| host::invalid("预测快照编码失败"))?;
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
        json!({"format":SNAPSHOT_FORMAT,"slot":slot,"count":count,"now":snapshot.view["now"]}),
        version,
    )
    .await?;
    Ok(())
}

async fn restore(host: &HostClient, head: &Value) -> Result<Snapshot, PluginFault> {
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
