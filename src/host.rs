//! 通过宿主服务读取账号目录并保存插件配置和额度快照。
use gateway_plugin_sdk::{
    ErrorCode, PluginFault,
    call::{
        host::{StateGetResult, StatePutResult},
        middleware::http::Version,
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    groups: Vec<String>,
    ids: Vec<String>,
    plans: Vec<String>,
    status: String,
    model: String,
    days: u16,
    interval: u16,
    auto: bool,
}
#[derive(Deserialize)]
struct Update {
    settings: Settings,
    version: Option<u64>,
}

pub async fn configure(host: &HostClient, payload: &[u8]) -> Result<Value, PluginFault> {
    let Update { settings, version } =
        serde_json::from_slice(payload).map_err(|_| invalid("配置格式错误"))?;
    if !matches!(settings.status.as_str(), "" | "enabled" | "disabled")
        || !matches!(settings.interval, 0 | 1 | 5 | 15 | 30 | 60)
        || settings.days > 3650
    {
        return Err(invalid("请检查状态、同步间隔和历史天数"));
    }
    let version = save(host, "settings", json!(settings), version).await?;
    Ok(json!({"version":version}))
}

#[derive(Deserialize, Serialize)]
struct Group {
    id: String,
    name: String,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    name: Option<String>,
    #[serde(skip_serializing)]
    email: Option<String>,
    #[serde(skip_serializing)]
    account_id: Option<String>,
    enabled: bool,
    pub plan_type: Option<String>,
    groups: Vec<Group>,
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
struct Response {
    code: u16,
    data: Page,
}

#[derive(Serialize)]
pub struct Directory {
    pub accounts: Vec<Account>,
    settings: Value,
    version: Option<u64>,
}

// 只向页面投影筛选所需字段，管理接口内的备注和连接信息不进入缓存。
pub async fn accounts(host: &HostClient) -> Result<Directory, PluginFault> {
    let mut accounts = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in 1.. {
        let mut response = host
            .dispatch_http(HttpRequest {
                settings: Value::Null,
                method: "GET".into(),
                uri: format!("/api/admin/accounts?provider=openai&page={page}&pageSize=100"),
                version: Version::Http11,
                headers: vec![],
                body: HttpBody::empty(),
                timeout_ms: Some(20000),
            })
            .await?;
        let mut bytes = Vec::new();
        while let Some(frame) = response.body.read().await? {
            if let HttpFrame::Data(chunk) = frame {
                bytes.extend_from_slice(&chunk);
            }
        }
        let result: Response =
            serde_json::from_slice(&bytes).map_err(|_| invalid("宿主账号列表或分组格式异常"))?;
        if response.status != 200 || result.code != 200 {
            return Err(invalid("读取宿主账号列表失败"));
        }
        let done = result.data.items.len() < 100;
        for mut item in result.data.items {
            if seen.insert(item.id.clone()) {
                item.resolve_name();
                accounts.push(item);
            }
        }
        if done {
            break;
        }
    }
    let (settings, version) = read(host, "settings").await?;
    Ok(Directory {
        accounts,
        settings,
        version,
    })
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
            "id":"local","name":name,"email":email,"accountId":upstream,"enabled":true,"groups":[]
        }))
        .unwrap();
        account.resolve_name();
        let row = json!(account);
        assert_eq!(row["name"], expected);
        assert!(row.get("email").is_none() && row.get("accountId").is_none());
    }
}
