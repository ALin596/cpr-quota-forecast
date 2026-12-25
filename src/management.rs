use crate::{
    history::{Cache, History},
    host,
};
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::QuotaFactsQuery,
        management::{
            ManagementPage, ManagementRegistration, ManagementRequest, ManagementResource,
            ManagementResponse, ManagementRoute,
        },
    },
    client::{TypedCall, TypedReply},
};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const JSON: &str = "application/json";

pub fn registration() -> ManagementRegistration {
    ManagementRegistration {
        routes: [
            "api/accounts",
            "api/settings",
            "api/preview",
            "api/sync",
            "api/rebuild",
            "api/quota",
            "api/refresh",
        ]
        .into_iter()
        .map(|path| ManagementRoute {
            method: "POST".into(),
            path: path.into(),
            request_content_types: vec![JSON.into()],
            response_content_types: vec![JSON.into()],
        })
        .collect(),
        pages: vec![ManagementPage {
            id: "quota-forecast".into(),
            title: "额度预测".into(),
            description: Some("未来 7 天 · 上海时间".into()),
            entry: "web/index.html".into(),
            icon: None,
        }],
        resources: ["web/index.html", "web/app.js", "web/app.css"]
            .into_iter()
            .map(|path| ManagementResource {
                path: path.into(),
                public: false,
            })
            .collect(),
        callbacks: vec![],
    }
}

async fn route(
    cache: &Mutex<Cache>,
    call: TypedCall<ManagementRequest>,
) -> Result<Value, PluginFault> {
    let host = call.host;
    let path = call.request.path.as_str();
    if path == "api/accounts" {
        let directory = host::accounts(&host).await?;
        let mut state = cache.lock().await;
        for account in &directory.accounts {
            let prior = state
                .plans
                .insert(account.id.clone(), account.plan_type.clone());
            if prior.is_some_and(|prior| prior != account.plan_type) {
                state.invalidate(&account.id);
            }
        }
        drop(state);
        return Ok(json!(directory));
    }
    if path == "api/settings" {
        return host::configure(&host, &call.payload).await;
    }
    if matches!(path, "api/sync" | "api/rebuild") {
        let mut state = cache.lock().await;
        let started = std::time::Instant::now();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let snapshot = state.sync(&host, now, path == "api/rebuild").await?;
        drop(state);
        host.call(
            "host.log",
            json!({
                "event":"quota_forecast.sync", "level":"info",
                "fields":{"records":snapshot["records"],"elapsed_ms":started.elapsed().as_millis(),"as_of_ms":now}
            }),
            vec![],
        )
        .await
        .map_err(gateway_plugin_sdk::client::SessionError::into_plugin_fault)?;
        return Ok(snapshot);
    }
    let query: QuotaFactsQuery = serde_json::from_slice(&call.payload)
        .map_err(|_| PluginFault::new(ErrorCode::InvalidInput, "请选择账号"))?;
    match call.request.path.as_str() {
        // 只有显式点击查询上游才调用此入口，常规同步只读取宿主已有观测。
        "api/refresh" => {
            host.refresh_account_quota(query).await?;
            Ok(json!({"ok":true}))
        }
        "api/preview" | "api/quota" => {
            let key = format!("account-{}", query.account_id);
            let (mut previous, version) = host::read(&host, &key).await?;
            // 套餐变化可能改变窗口结构，不沿用旧套餐的容量或窗口缺失标记。
            let plan = json!(cache.lock().await.plans.get(&query.account_id));
            if previous["plan"] != plan {
                previous = Value::Null;
            }
            if path == "api/preview" && previous["schema"] == 2 {
                return Ok(previous);
            }
            let quota = host.quota_details(query).await?;
            if path == "api/preview" {
                return History::default().report(&host, quota, 0).await;
            }
            let (now, history) = cache.lock().await.account(&quota.account_id);
            let mut report = history.report(&host, quota, now).await?;
            report["plan"] = plan;
            // 已观测过的窗口临时消失时保留缺失标记，避免错误放大余额。
            for window in ["short", "week"] {
                let field = format!("{window}Expected");
                report[&field] = json!(
                    !report[window].is_null()
                        || !previous[window].is_null()
                        || previous[&field] == true
                );
            }
            if report["error"].is_null() && now > previous["asOf"].as_i64().unwrap_or(0) {
                if report.to_string().len() > 250_000 {
                    report["cacheError"] = json!("账号统计超出单条缓存容量");
                } else if let Err(e) = host::save(&host, &key, report.clone(), version).await {
                    report["cacheError"] = json!(e.message);
                }
            }
            // 用量已由同步接口一次性下发，分批额度响应只传更新字段。
            report["hours"] = Value::Null;
            Ok(report)
        }
        _ => Err(PluginFault::new(ErrorCode::InvalidInput, "未知管理接口")),
    }
}

pub async fn handle(
    cache: Arc<Mutex<Cache>>,
    call: TypedCall<ManagementRequest>,
) -> Result<TypedReply<ManagementResponse>, PluginFault> {
    let (status, value) = match route(&cache, call).await {
        Ok(data) => (200, data),
        Err(error) => (
            error.http_status.unwrap_or(400),
            json!({"message":error.message}),
        ),
    };
    let payload = serde_json::to_vec(&value)
        .map_err(|_| PluginFault::new(ErrorCode::Fault, "预测数据编码失败"))?;
    Ok(TypedReply::new(ManagementResponse {
        headers: vec![],
        status,
        content_type: JSON.into(),
    })
    .with_payload(payload))
}
