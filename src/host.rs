//! 通过宿主服务读取账号目录并保存插件配置和额度快照
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        host::{StateGetResult, StatePutResult},
        middleware::{MiddlewareHeader, http::Version},
    },
    client::{HostClient, HttpBody, HttpFrame, HttpRequest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub fn invalid(message: &str) -> PluginFault {
    PluginFault::new(ErrorCode::InvalidInput, message)
}

pub async fn read(host: &HostClient, key: &str) -> Result<(Value, Option<u64>), PluginFault> {
    let response = host
        .call(
            "host.state.get",
            json!({"namespace":"forecast","key":key}),
            vec![],
        )
        .await
        .map_err(|e| e.into_plugin_fault())?;
    let state: StateGetResult =
        serde_json::from_value(response.result).map_err(|_| invalid("读取插件状态失败"))?;
    Ok(match state.record {
        Some(row) => (row.value, Some(row.version)),
        None => (Value::Null, None),
    })
}

pub async fn save(
    host: &HostClient,
    key: &str,
    value: Value,
    version: Option<u64>,
) -> Result<u64, PluginFault> {
    let response = host
        .call(
            "host.state.put",
            json!({"namespace":"forecast","key":key,"value":value,"expected_version":version}),
            vec![],
        )
        .await
        .map_err(|e| e.into_plugin_fault())?;
    let state: StatePutResult =
        serde_json::from_value(response.result).map_err(|_| invalid("保存插件状态失败"))?;
    Ok(state.version)
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(flatten)]
    pub scope: crate::settings::Scope,
    pub status: String,
    pub model: String,
    pub days: u16,
    pub interval: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            scope: crate::settings::Scope::default(),
            status: "enabled".into(),
            model: String::new(),
            days: 28,
            interval: 5,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), PluginFault> {
        if !matches!(self.status.as_str(), "" | "enabled" | "disabled")
            || !matches!(self.interval, 0 | 1 | 5 | 10 | 15 | 30 | 60)
            || self.days > 3650
        {
            return Err(invalid("请检查状态、同步间隔和历史天数"));
        }
        Ok(())
    }
}
#[derive(Deserialize)]
struct Update {
    settings: Settings,
    version: Option<u64>,
}

pub async fn configure(host: &HostClient, payload: &[u8]) -> Result<Value, PluginFault> {
    let Update { settings, version } =
        serde_json::from_slice(payload).map_err(|_| invalid("配置格式错误"))?;
    settings.validate()?;
    let version = save(host, "settings", json!(settings), version).await?;
    Ok(json!({"version":version}))
}

#[derive(Deserialize, Serialize)]
pub struct Group {
    pub id: String,
    pub name: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub name: Option<String>,
    #[serde(skip_serializing)]
    email: Option<String>,
    #[serde(skip_serializing)]
    account_id: Option<String>,
    pub enabled: bool,
    pub status: String,
    #[serde(skip_serializing)]
    pub error_reason: Option<String>,
    #[serde(skip_serializing)]
    pub quota: Option<Restrictions>,
    pub plan_type: Option<String>,
    pub groups: Vec<Group>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Restrictions {
    pub rate_limit_reason: Option<String>,
    pub rate_limited_until: Option<String>,
    pub model_rate_limits: Vec<Value>,
    pub paused_windows: Vec<String>,
}

impl Account {
    // 与宿主账号列表共用显示顺序，筛选和表格只接收最终选中的名称。
    fn resolve_name(&mut self) {
        let label = [
            self.name.as_deref(),
            self.email.as_deref(),
            self.account_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or(&self.id);
        self.name = Some(label.to_owned());
    }
}

#[derive(Deserialize)]
struct Page {
    items: Vec<Account>,
}
#[derive(Deserialize)]
struct Response<T> {
    code: u16,
    data: T,
}

// 账号目录和实例配置统一通过宿主内部管理路由，错误时只返回安全提示
pub async fn admin<T: serde::de::DeserializeOwned>(
    host: &HostClient,
    uri: String,
    payload: Option<Value>,
) -> Result<T, PluginFault> {
    let (method, headers, body) = match payload {
        Some(value) => (
            "POST",
            vec![MiddlewareHeader {
                name: "content-type".into(),
                value: b"application/json".to_vec(),
            }],
            HttpBody::from_bytes(value.to_string().into_bytes()),
        ),
        None => ("GET", vec![], HttpBody::empty()),
    };
    let mut response = host
        .dispatch_http(HttpRequest {
            settings: Value::Null,
            method: method.into(),
            uri,
            version: Version::Http11,
            headers,
            body,
            timeout_ms: Some(20000),
        })
        .await
        .map_err(|_| invalid("宿主请求未完成，请刷新核对"))?;
    let mut bytes = Vec::new();
    while let Some(frame) = response.body.read().await? {
        if let HttpFrame::Data(chunk) = frame {
            bytes.extend_from_slice(&chunk);
        }
    }
    if response.status == 409 {
        // 启动风险与版本冲突共用 409，只展示宿主管理信封的公开提示
        #[derive(Deserialize)]
        struct Conflict {
            message: String,
        }
        if let Ok(conflict) = serde_json::from_slice::<Conflict>(&bytes) {
            return Err(invalid(&conflict.message));
        }
    }
    if response.status != 200 {
        return Err(invalid(&format!(
            "宿主请求失败（HTTP {}）",
            response.status
        )));
    }
    let result: Response<T> =
        serde_json::from_slice(&bytes).map_err(|_| invalid("宿主响应格式异常"))?;
    if result.code != 200 {
        return Err(invalid("宿主操作失败"));
    }
    Ok(result.data)
}

// 只向页面投影筛选所需字段，管理接口内的备注和连接信息不进入缓存
pub async fn accounts(host: &HostClient) -> Result<Vec<Account>, PluginFault> {
    let mut accounts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in 1.. {
        let result: Page = admin(
            host,
            format!("/api/admin/accounts?provider=openai&page={page}&pageSize=100"),
            None,
        )
        .await?;
        let done = result.items.len() < 100;
        for mut item in result.items {
            if seen.insert(item.id.clone()) {
                item.resolve_name();
                accounts.push(item);
            }
        }
        if done {
            break;
        }
    }
    Ok(accounts)
}

#[test]
fn account_label_uses_first_nonblank_identity() {
    for (name, email, upstream, expected) in [
        (
            Some(" 名称 "),
            Some("a@example.org"),
            Some("upstream"),
            "名称",
        ),
        (
            Some(" "),
            Some("a@example.org"),
            Some("upstream"),
            "a@example.org",
        ),
        (None, Some(" "), Some("upstream"), "upstream"),
        (None, None, None, "local"),
    ] {
        let mut account: Account = serde_json::from_value(json!({
            "id":"local","name":name,"email":email,"accountId":upstream,"enabled":true,"status":"normal","groups":[]
        }))
        .unwrap();
        account.resolve_name();
        let row = json!(account);
        assert_eq!(row["name"], expected);
        assert!(row.get("email").is_none() && row.get("accountId").is_none());
    }
}
