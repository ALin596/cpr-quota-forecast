use crate::history::Cache;
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        data::{AccountFactsQuery, QuotaFactsQuery},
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
        routes: ["api/sync", "api/quota", "api/refresh"]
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
    if call.request.path == "api/sync" {
        let mut cursor = None;
        let mut accounts = Vec::new();
        loop {
            let page = host
                .account_facts(AccountFactsQuery {
                    provider_id: None,
                    cursor,
                    limit: 200,
                })
                .await?;
            for a in page.accounts {
                accounts.push(json!({
                    "id": a.account_id, "name": a.name, "groups": a.group_ids,
                    "enabled": a.enabled, "provider": a.provider_id
                }));
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let mut state = cache.lock().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        state.sync(&host, now).await?;
        drop(state);
        host.call(
            "host.log",
            json!({
                "event":"quota_forecast.sync", "level":"info",
                "fields":{"accounts":accounts.len(),"as_of_ms":now}
            }),
            vec![],
        )
        .await
        .map_err(gateway_plugin_sdk::client::SessionError::into_plugin_fault)?;
        return Ok(json!({"accounts":accounts,"now":now}));
    }
    let query: QuotaFactsQuery = serde_json::from_slice(&call.payload)
        .map_err(|_| PluginFault::new(ErrorCode::InvalidInput, "请选择账号"))?;
    match call.request.path.as_str() {
        // 只有显式点击查询上游才调用此入口，常规同步只读取宿主已有观测。
        "api/refresh" => {
            host.refresh_account_quota(query).await?;
            Ok(json!({"ok":true}))
        }
        "api/quota" => {
            let quota = host.quota_details(query).await?;
            let history = cache.lock().await.account(&quota.account_id);
            history.report(&host, quota).await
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
