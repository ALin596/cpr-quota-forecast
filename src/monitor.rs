//! 在宿主串行维护回调中比较完整目录，先提交本轮基线再执行外部推送
use crate::{
    host::{self, Account, invalid},
    notification::{
        Delivery,
        template::{Change, Summary},
    },
    settings::{Config, Scope, Settings},
    snapshot::{Forecast, now_ms},
};
use gateway_plugin_sdk::{PluginFault, client::HostClient};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use tokio::sync::OnceCell;

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
enum Status {
    Normal,
    Disabled,
    Banned,
    Expired,
    Invalid,
    Unverified,
    Token,
    Error,
    Exhausted,
    Paused,
    Limited,
    Protected,
    ModelLimited,
}

impl Status {
    fn from_account(a: &Account) -> Result<Self, PluginFault> {
        if !a.enabled {
            return Ok(Self::Disabled);
        }
        Ok(match a.status.as_str() {
            "normal" => Self::Normal,
            "disabled" => Self::Disabled,
            "error" => match a.error_reason.as_deref() {
                Some("credential_expired") => Self::Expired,
                Some("credential_invalid") => Self::Invalid,
                Some("account_banned") => Self::Banned,
                Some("account_unverified") => Self::Unverified,
                Some("access_token_expired") => Self::Token,
                _ => Self::Error,
            },
            "quota_exhausted" => Self::Exhausted,
            "quota_paused" => Self::Paused,
            "rate_limited" => match &a.quota {
                Some(q) if q.rate_limit_reason.as_deref() == Some("error_protection") => {
                    Self::Protected
                }
                // 账号列表把模型限流也归为限流，其他模型仍有供给，额度暂停则优先排除
                Some(q)
                    if q.rate_limited_until.is_none()
                        && q.rate_limit_reason.is_none()
                        && !q.model_rate_limits.is_empty() =>
                {
                    if q.paused_windows.is_empty() {
                        Self::ModelLimited
                    } else {
                        Self::Paused
                    }
                }
                _ => Self::Limited,
            },
            _ => return Err(invalid("宿主返回了未知账号状态")),
        })
    }

    fn event(self) -> &'static str {
        match self {
            Self::Normal => "recovery",
            Self::Disabled => "disabled",
            Self::Banned => "account_banned",
            Self::Unverified => "account_unverified",
            Self::Exhausted => "quota_exhausted",
            Self::Paused => "quota_paused",
            Self::Limited | Self::Protected | Self::ModelLimited => "rate_limited",
            Self::Token | Self::Invalid | Self::Expired | Self::Error => "credentials",
        }
    }

    fn description(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Normal => ("正常", "已恢复正常", "无需处理"),
            Self::Disabled => ("已停用", "管理员已停用账号", "请检查启用设置"),
            Self::Banned => ("异常", "上游账号已停用或封禁", "请检查上游账号"),
            Self::Unverified => ("异常", "账号需要身份验证", "请完成身份验证"),
            Self::Invalid => ("异常", "登录凭据无效", "请检查凭据"),
            Self::Expired => ("异常", "登录凭据已过期或会话已结束", "请重新授权"),
            Self::Token => ("异常", "访问令牌已过期", "请检查自动刷新结果"),
            Self::Error => ("异常", "账号状态异常", "请在 CPR 查看详情"),
            Self::Exhausted => ("额度耗尽", "额度耗尽", "请检查重置时间"),
            Self::Paused => ("额度暂停", "已达到额度限制", "请检查额度设置"),
            Self::Limited => ("限流", "上游临时限流", "请检查冷却时间"),
            Self::Protected => ("限流", "触发错误保护", "请检查保护规则"),
            Self::ModelLimited => ("模型限流", "部分模型限流", "请检查模型冷却时间"),
        }
    }
}

impl Scope {
    pub fn includes(&self, a: &Account) -> bool {
        (self.ids.is_empty() || self.ids.contains(&a.id))
            && (self.plans.is_empty()
                || self
                    .plans
                    .iter()
                    .any(|p| p == a.plan_type.as_deref().unwrap_or("未知")))
            && (self.groups.is_empty()
                || self.groups.iter().any(|id| {
                    (id.is_empty() && a.groups.is_empty()) || a.groups.iter().any(|g| &g.id == id)
                }))
    }
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    started: i64,
    statuses: HashMap<String, Status>,
    pending: HashSet<String>,
    report: Report,
}

#[derive(Default, Deserialize, Serialize)]
struct Report {
    checked: i64,
    total: usize,
    available: usize,
    disabled: usize,
    errors: usize,
    sending: bool,
    results: Vec<Delivery>,
    failure: Option<String>,
}

impl State {
    async fn load(host: &HostClient) -> Result<(Self, Option<u64>), PluginFault> {
        let (data, version) = host::read(host, "monitor-state").await?;
        let state = if version.is_some() {
            serde_json::from_value(data).map_err(|_| invalid("无法读取监控基线"))?
        } else {
            Self::default()
        };
        Ok((state, version))
    }

    fn observe<'a>(
        &mut self,
        settings: &Settings,
        accounts: &'a [Account],
        now: i64,
    ) -> Result<(Vec<Change>, Vec<&'a Account>), PluginFault> {
        let mut statuses = HashMap::new();
        let mut pending = HashSet::new();
        let mut changes = Vec::new();
        let mut usable = Vec::new();
        let mut report = Report {
            checked: now,
            ..Report::default()
        };
        for account in accounts.iter().filter(|a| settings.scope.includes(a)) {
            let status = Status::from_account(account)?;
            report.total += 1;
            match status {
                Status::Normal | Status::ModelLimited => usable.push(account),
                Status::Disabled => report.disabled += 1,
                _ => report.errors += 1,
            }
            let id = &account.id;
            let previous = self.statuses.get(id).copied();
            // 首次令牌到期保留上次稳定状态，自动续期成功时也不会产生虚假的恢复提醒
            if status == Status::Token && previous != Some(status) && !self.pending.contains(id) {
                pending.insert(id.clone());
                if let Some(old) = previous {
                    statuses.insert(id.clone(), old);
                }
                continue;
            }
            statuses.insert(id.clone(), status);
            let recovered = status == Status::Normal;
            if previous == Some(status) || !settings.listens(status.event()) {
                continue;
            }
            if previous.is_none()
                && (recovered
                    || (!settings.initial
                        && (self.report.checked == 0 || self.pending.contains(id))))
            {
                continue;
            }
            if recovered && previous.is_some_and(|old| !settings.listens(old.event())) {
                continue;
            }
            let (label, reason, suggestion) = status.description();
            changes.push(Change {
                name: account.name.as_deref().unwrap_or(id).into(),
                plan: account.plan_type.as_deref().unwrap_or("未知").into(),
                groups: if account.groups.is_empty() {
                    "未分组".into()
                } else {
                    account
                        .groups
                        .iter()
                        .map(|g| g.name.as_str())
                        .collect::<Vec<_>>()
                        .join("、")
                },
                previous: previous.map_or("首次发现", |s| {
                    if s == Status::Normal {
                        "正常"
                    } else {
                        s.description().1
                    }
                }),
                status: label,
                reason,
                suggestion,
                recovered,
            });
        }
        report.available = usable.len();
        report.results = std::mem::take(&mut self.report.results);
        report.sending = self.report.sending || !changes.is_empty();
        self.report = report;
        self.statuses = statuses;
        self.pending = pending;
        Ok((changes, usable))
    }
}

pub async fn report(host: &HostClient, settings: &Settings) -> Result<Value, PluginFault> {
    let (state, _) = State::load(host).await?;
    // 更换范围后，首轮检查完成前只展示新范围的状态
    if state.started != settings.started {
        return Ok(json!(Report::default()));
    }
    Ok(json!(state.report))
}

pub async fn check(
    host: &HostClient,
    config: &Config,
    forecast: &Forecast,
    directory: &OnceCell<Vec<Account>>,
) -> Result<(), PluginFault> {
    let settings = &config.settings;
    if !settings.enabled {
        return Ok(());
    }
    let (mut state, version) = State::load(host).await?;
    if state.started != settings.started {
        state = State {
            started: settings.started,
            ..State::default()
        };
    }
    if now_ms() - state.report.checked < i64::from(settings.interval) * 60_000 {
        return Ok(());
    }
    let result = directory.get_or_try_init(|| host::accounts(host)).await;
    let (changes, usable) =
        match result.and_then(|accounts| state.observe(settings, accounts, now_ms())) {
            Ok(observation) => observation,
            Err(error) => {
                state.report.failure = Some("读取账号状态失败，已保留上次结果".into());
                host::save(host, "monitor-state", json!(state), version).await?;
                return Err(error);
            }
        };
    // 维护失败可能被宿主重试。先以精确版本认领这一轮，发送结果未知时避免重复提交
    let version = host::save(host, "monitor-state", json!(state), version).await?;
    if changes.is_empty() {
        return Ok(());
    }
    let summary = Summary {
        time: state.report.checked,
        total: state.report.total,
        available: usable.len(),
        balance: forecast.balance(&usable, state.report.checked),
    };
    let mut results = Vec::new();
    let size = if settings.merge { changes.len() } else { 1 };
    for batch in changes.chunks(size) {
        let message = settings.templates.message(batch, &summary)?;
        for channel in settings.channels() {
            results.push(config.secrets.send(host, channel, &message).await);
        }
    }
    let failed = results.iter().filter(|r| !r.success).count();
    state.report.results = results;
    state.report.sending = false;
    host::save(host, "monitor-state", json!(state), Some(version)).await?;
    let fields = json!({"changed": changes.len(), "available": usable.len(), "failed": failed});
    host.call(
        "host.log",
        json!({"event":"quota_forecast.notify", "level":"info", "fields":fields}),
        vec![],
    )
    .await
    .map_err(|e| e.into_plugin_fault())?;
    Ok(())
}
