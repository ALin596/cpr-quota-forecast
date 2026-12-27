//! 监控参数与推送凭据随实例一次提交，页面只获得凭据是否存在的标记
use crate::{
    host::{admin, invalid},
    notification::{Channel, Secrets, template::Templates, webhook::Webhook},
    snapshot::now_ms,
};
use gateway_plugin_sdk::{PluginFault, client::HostClient};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub groups: Vec<String>,
    pub plans: Vec<String>,
    pub ids: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub interval: u16,
    pub scope: Scope,
    pub events: Vec<String>,
    pub initial: bool,
    pub merge: bool,
    pub server_chan: bool,
    pub webhook: bool,
    pub templates: Templates,
    pub alerts: crate::alerts::Rules,
    pub started: i64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            interval: 1,
            scope: Scope::default(),
            events: [
                "account_banned",
                "credentials",
                "account_unverified",
                "disabled",
                "recovery",
            ]
            .map(String::from)
            .into(),
            initial: false,
            merge: true,
            server_chan: false,
            webhook: false,
            templates: Templates::default(),
            alerts: crate::alerts::Rules::default(),
            started: 0,
        }
    }
}

impl Settings {
    pub fn channels(&self) -> impl Iterator<Item = Channel> {
        [
            self.server_chan.then_some(Channel::ServerChan),
            self.webhook.then_some(Channel::Webhook),
        ]
        .into_iter()
        .flatten()
    }

    pub fn listens(&self, event: &str) -> bool {
        self.events.iter().any(|key| key == event)
    }
}

pub struct Config {
    pub settings: Settings,
    pub secrets: Secrets,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Edit {
    settings: Settings,
    revision: u64,
    compatibility_confirmation: Option<CompatibilityConfirmation>,
    send_key: Option<String>,
    webhook: Option<Webhook>,
    #[serde(default)]
    clear_key: bool,
    #[serde(default)]
    clear_webhook: bool,
    channel: Option<Channel>,
    event: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Instance {
    id: String,
    name: String,
    artifact_sha256: String,
    enabled: bool,
    revision: u64,
    runtime: Runtime,
    bindings: Value,
    compatibility_warning: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompatibilityConfirmation {
    host_fingerprint: String,
    instance_id: String,
    instance_revision: u64,
    artifact_sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompatibilityPlan {
    compatibility_warning: String,
    compatibility_confirmation: CompatibilityConfirmation,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    actual_revision: Option<u64>,
}

async fn instance(host: &HostClient, id: &str) -> Result<Instance, PluginFault> {
    let list: Vec<Instance> = admin(host, "/api/admin/plugins/instances".into(), None).await?;
    list.into_iter()
        .find(|i| i.id == id && i.enabled && i.runtime.actual_revision == Some(i.revision))
        .ok_or_else(|| invalid("实例正在更新，请刷新后再试"))
}

impl Config {
    pub fn read(config: &Value) -> Result<Self, PluginFault> {
        let settings: Settings = config
            .get("monitor")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| invalid("监控配置格式错误"))?
            .unwrap_or_default();
        settings.alerts.validate()?;
        let secrets = Secrets {
            send_key: config["sendKey"].as_str().map(String::from),
            webhook: config["webhook"]
                .as_str()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| invalid("Webhook 配置格式错误"))?,
        };
        Ok(Self { settings, secrets })
    }

    pub async fn route(
        mut self,
        host: &HostClient,
        id: &str,
        path: &str,
        payload: &[u8],
    ) -> Result<Value, PluginFault> {
        if path == "api/monitor" {
            let current = instance(host, id).await?;
            // 只把本次启动的风险和确认信息交给页面，版本草稿中的配置不参与编辑
            let plan = if current.compatibility_warning.is_some() {
                let uri = format!(
                    "/api/admin/plugins/instances/version-plan?id={id}&artifactSha256={}",
                    current.artifact_sha256
                );
                let plan: CompatibilityPlan = admin(host, uri, None).await?;
                if plan.compatibility_confirmation.instance_revision != current.revision {
                    return Err(invalid("实例配置已变更，请刷新后再保存"));
                }
                Some(plan)
            } else {
                None
            };
            return Ok(
                json!({"settings":self.settings,"revision":current.revision,"defaults":Templates::default(),
                "compatibility":plan,
                "hasKey":self.secrets.send_key.is_some(),"hasWebhook":self.secrets.webhook.is_some()}),
            );
        }
        let mut edit: Edit = serde_json::from_slice(payload)
            .map_err(|_| invalid("请检查监控配置及 Webhook 键值对格式"))?;
        let settings = &mut edit.settings;
        let mut secrets = json!({});
        if edit.clear_key {
            secrets["sendKey"] = Value::Null;
            self.secrets.send_key = None;
        } else if let Some(key) = edit.send_key.take() {
            secrets["sendKey"] = json!(key);
            self.secrets.send_key = Some(key);
        }
        if edit.clear_webhook {
            secrets["webhook"] = Value::Null;
            self.secrets.webhook = None;
        } else if let Some(webhook) = edit.webhook.take() {
            let encoded = json!(webhook).to_string();
            if encoded.len() > 8192 {
                return Err(invalid("Webhook 配置超过宿主单项密钥上限 8192 字节"));
            }
            secrets["webhook"] = Value::String(encoded);
            self.secrets.webhook = Some(webhook);
        }
        if path == "api/monitor/test" {
            let channel = edit.channel.ok_or_else(|| invalid("请选择测试渠道"))?;
            let vars = settings
                .templates
                .sample(edit.event.as_deref().unwrap_or("abnormal"))?;
            return Ok(json!(self.secrets.send(host, channel, &vars).await));
        }
        if !matches!(settings.interval, 1 | 5 | 10 | 15 | 30 | 60) {
            return Err(invalid("请选择检查间隔"));
        }
        settings.alerts.prepare(&self.settings.alerts)?;
        if (settings.enabled || settings.alerts.enabled()) && settings.channels().next().is_none() {
            return Err(invalid("请在消息推送中启用至少一个渠道"));
        }
        if settings.enabled && !settings.events.iter().any(|e| e != "recovery") {
            return Err(invalid("开启账号监控需要选择异常事件"));
        }
        for event in ["abnormal", "batch", "recovery", "quotaLow", "quotaRecovery"] {
            let vars = settings.templates.sample(event)?;
            for channel in settings.channels() {
                self.secrets.request(channel, &vars)?;
            }
        }
        // 用户重新开启或更换监控范围时建立新基线，模板与渠道修改沿用原观测
        settings.started = if settings.enabled
            && (!self.settings.enabled || settings.scope != self.settings.scope)
        {
            now_ms()
        } else {
            self.settings.started
        };
        let current = instance(host, id).await?;
        let _: Value = admin(
            host,
            "/api/admin/plugins/instances/update".into(),
            Some(edit.instance_update(current, secrets)?),
        )
        .await?;
        Ok(json!({"saved":true}))
    }
}

impl Edit {
    fn instance_update(self, current: Instance, secrets: Value) -> Result<Value, PluginFault> {
        if current.revision != self.revision {
            return Err(invalid("实例配置已变更，请刷新后再保存"));
        }
        let mut change = json!({
            "id": current.id,
            "instance": {
                "expectedRevision": self.revision,
                "name": current.name,
                "artifactSha256": current.artifact_sha256,
                "enabled": true,
                "bindings": current.bindings,
                "configuration": {"monitor": self.settings},
                "secrets": secrets
            }
        });
        // 宿主复核用户确认时的指纹、实例版本和制品，保存时重新生成会跳过变更检查
        if let Some(confirmation) = self.compatibility_confirmation {
            change["instance"]["compatibilityConfirmation"] = json!(confirmation);
        }
        Ok(change)
    }
}

#[test]
fn startup_confirmation_applies_only_to_the_edited_revision() {
    let confirmation = json!({
        "hostFingerprint":"host", "instanceId":"test", "instanceRevision":7, "artifactSha256":"package"
    });
    let current = |revision| {
        serde_json::from_value(json!({
            "id":"test", "name":"预测", "artifactSha256":"package", "enabled":true,
            "revision":revision, "runtime":{"actualRevision":revision}, "bindings":[],
            "compatibilityWarning":"版本不兼容"
        }))
        .unwrap()
    };
    let edit = || {
        serde_json::from_value::<Edit>(json!({
            "settings":{}, "revision":7, "compatibilityConfirmation":confirmation
        }))
        .unwrap()
    };
    let update = edit().instance_update(current(7), json!({})).unwrap();
    let instance = &update["instance"];
    assert_eq!(instance["compatibilityConfirmation"], confirmation);
    assert_eq!(instance["expectedRevision"], 7);
    assert!(Config::read(&instance["configuration"]).is_ok());
    assert!(edit().instance_update(current(8), json!({})).is_err());
}
