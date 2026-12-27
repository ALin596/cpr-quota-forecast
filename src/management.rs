//! 管理页面只读取完整快照，主动查询上游需要独立操作
use crate::{
    host,
    snapshot::{Forecast, Mode},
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
use std::sync::Arc;

const JSON: &str = "application/json";

pub fn registration() -> ManagementRegistration {
    ManagementRegistration {
        routes: [
            "api/monitor",
            "api/monitor/accounts",
            "api/monitor/status",
            "api/monitor/save",
            "api/monitor/test",
            "api/monitor/preview",
            "api/snapshot",
            "api/forecast",
            "api/settings",
            "api/sync",
            "api/rebuild",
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
    forecast: &Forecast,
    configuration: &Value,
    call: TypedCall<ManagementRequest>,
) -> Result<Value, PluginFault> {
    let host = call.host;
    let path = call.request.path.as_str();
    match path {
        "api/forecast" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Query {
                now: i64,
                settings: host::Settings,
            }
            let input: Query = serde_json::from_slice(&call.payload)
                .map_err(|_| host::invalid("预测参数格式错误"))?;
            input.settings.validate()?;
            let result = forecast.predict(&input.settings)?;
            // 页面目录与走势需来自同一轮，跨轮时要求页面读取最新快照
            Ok(if result.now == input.now {
                json!(result)
            } else {
                Value::Null
            })
        }
        "api/monitor/accounts" => Ok(json!(host::accounts(&host).await?)),
        "api/monitor/status" => {
            let config = crate::settings::Config::read(configuration)?;
            let mut report = crate::monitor::report(&host, &config.settings).await?;
            report["alerts"] = crate::alerts::report(&host, &config.settings.alerts).await?;
            Ok(report)
        }
        "api/monitor/preview" => {
            let input: Value = serde_json::from_slice(&call.payload)
                .map_err(|_| host::invalid("预览请求格式错误"))?;
            let templates: crate::notification::template::Templates =
                serde_json::from_value(input["templates"].clone())
                    .map_err(|_| host::invalid("请检查消息模板"))?;
            let vars = templates.sample(input["event"].as_str().unwrap_or("abnormal"))?;
            Ok(json!({"title":vars["title"],"content":vars["content"]}))
        }
        "api/monitor" | "api/monitor/save" | "api/monitor/test" => {
            crate::settings::Config::read(configuration)?
                .route(&host, &call.context.instance_id, path, &call.payload)
                .await
        }
        "api/settings" => host::configure(&host, &call.payload).await,
        "api/refresh" => {
            let query: QuotaFactsQuery =
                serde_json::from_slice(&call.payload).map_err(|_| host::invalid("请选择账号"))?;
            host.refresh_account_quota(query).await?;
            Ok(json!({"ok":true}))
        }
        "api/snapshot" | "api/sync" | "api/rebuild" => {
            let input: Value = serde_json::from_slice(&call.payload)
                .map_err(|_| host::invalid("快照请求格式错误"))?;
            let since = input["since"].as_i64();
            if path != "api/snapshot" {
                let mode = match path {
                    "api/rebuild" => Mode::Rebuild,
                    _ if input["afterRefresh"] == true => Mode::AfterRefresh,
                    _ => Mode::Manual,
                };
                let config = crate::settings::Config::read(configuration)?;
                forecast
                    .update(&host, mode, &tokio::sync::OnceCell::new(), &config)
                    .await?;
            }
            let mut data = forecast.view(since);
            if since.is_none() {
                let (settings, version) = host::read(&host, "settings").await?;
                data["settings"] = settings;
                data["version"] = json!(version);
            }
            Ok(data)
        }
        _ => Err(host::invalid("未知管理接口")),
    }
}

pub async fn handle(
    cache: Arc<Forecast>,
    configuration: Arc<Value>,
    call: TypedCall<ManagementRequest>,
) -> Result<TypedReply<ManagementResponse>, PluginFault> {
    let (status, value) = match route(&cache, &configuration, call).await {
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
