//! 每次完整同步后按保存的默认范围检查余额，当前与未来规则独立记录告警状态
use crate::{
    forecast::{Balance, Prediction},
    host::{self, invalid},
    notification::{
        Delivery,
        template::{QuotaEvent, Summary},
    },
    settings::Config,
    snapshot::{Forecast, now_ms},
};
use gateway_plugin_sdk::{PluginFault, client::HostClient};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    enabled: bool,
    threshold: f64,
    #[serde(default)]
    since: i64,
}

impl Rule {
    fn disabled(threshold: f64) -> Self {
        Self {
            enabled: false,
            threshold,
            since: 0,
        }
    }

    fn prepare(&mut self, old: &Rule, horizon_changed: bool) {
        self.since = if self.enabled
            && (!old.enabled || self.threshold != old.threshold || horizon_changed)
        {
            now_ms()
        } else {
            old.since
        };
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    current: Rule,
    future: Rule,
    hours: u16,
    recovery: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            current: Rule::disabled(300.),
            future: Rule::disabled(200.),
            hours: 6,
            recovery: false,
        }
    }
}

impl Rules {
    pub fn enabled(&self) -> bool {
        self.current.enabled || self.future.enabled
    }

    pub fn validate(&self) -> Result<(), PluginFault> {
        if !(1..=168).contains(&self.hours) {
            return Err(invalid("预警时间必须为 1 至 168 个整小时"));
        }
        if [&self.current, &self.future]
            .iter()
            .any(|r| !r.threshold.is_finite() || r.threshold <= 0.)
        {
            return Err(invalid("预警阈值必须大于零"));
        }
        Ok(())
    }

    pub fn prepare(&mut self, old: &Self) -> Result<(), PluginFault> {
        self.validate()?;
        self.current.prepare(&old.current, false);
        self.future.prepare(&old.future, self.hours != old.hours);
        Ok(())
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Reading {
    since: i64,
    amount: Option<f64>,
    low: bool,
}

impl Reading {
    fn update(
        &mut self,
        rule: &Rule,
        hours: u16,
        amount: Option<f64>,
        recovery: bool,
    ) -> Option<QuotaEvent> {
        if self.since != rule.since || !rule.enabled {
            *self = Self {
                since: rule.since,
                ..Self::default()
            };
        }
        if !rule.enabled {
            return None;
        }
        // 缺少估值时暂停判断，保留上次有效状态，避免恢复观测时重复告警
        self.amount = amount;
        let amount = amount?;
        let low = amount < rule.threshold;
        if self.low == low {
            return None;
        }
        self.low = low;
        (low || recovery).then_some(QuotaEvent {
            hours,
            threshold: rule.threshold,
            amount,
            recovered: !low,
        })
    }
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    basis: host::Settings,
    checked: i64,
    current: Reading,
    future: Reading,
    results: Vec<Delivery>,
    sending: bool,
}

impl State {
    fn evaluate(&mut self, rules: &Rules, prediction: &Prediction) -> Vec<QuotaEvent> {
        self.checked = prediction.now;
        let amount = (prediction.count + prediction.exhausted > 0).then_some(prediction.current);
        // 小时点按 1 到 168 排列，使用指定时刻消耗和重置后的余额
        let future = prediction
            .points
            .get(usize::from(rules.hours) - 1)
            .map(|p| p.available);
        [
            self.current
                .update(&rules.current, 0, amount, rules.recovery),
            self.future
                .update(&rules.future, rules.hours, future, rules.recovery),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

async fn load(host: &HostClient) -> Result<(State, Option<u64>), PluginFault> {
    let (data, version) = host::read(host, "quota-alerts").await?;
    let state = if version.is_some() {
        serde_json::from_value(data).map_err(|_| invalid("读取额度预警记录失败"))?
    } else {
        State::default()
    };
    Ok((state, version))
}

async fn basis(host: &HostClient) -> Result<host::Settings, PluginFault> {
    let (data, version) = host::read(host, "settings").await?;
    if version.is_none() {
        return Ok(host::Settings::default());
    }
    let mut settings: host::Settings =
        serde_json::from_value(data).map_err(|_| invalid("读取默认预测范围失败"))?;
    // 调整同步间隔不影响预测口径，也不应重新触发低余额提醒
    settings.interval = host::Settings::default().interval;
    Ok(settings)
}

pub async fn report(host: &HostClient, rules: &Rules) -> Result<Value, PluginFault> {
    if !rules.enabled() {
        return Ok(Value::Null);
    }
    let (state, _) = load(host).await?;
    if state.checked == 0
        || state.basis != basis(host).await?
        || state.current.since != rules.current.since
        || state.future.since != rules.future.since
    {
        return Ok(Value::Null);
    }
    Ok(json!({
        "checked": state.checked, "hours": rules.hours,
        "currentEnabled": rules.current.enabled, "futureEnabled": rules.future.enabled,
        "current": state.current, "future": state.future,
        "sending": state.sending, "results": state.results
    }))
}

pub async fn check(
    host: &HostClient,
    config: &Config,
    forecast: &Forecast,
) -> Result<(), PluginFault> {
    let rules = &config.settings.alerts;
    if !rules.enabled() {
        return Ok(());
    }
    let basis = basis(host).await?;
    let prediction = forecast.predict(&basis)?;
    let (mut state, version) = load(host).await?;
    if state.basis != basis {
        state = State {
            basis,
            ..State::default()
        };
    }
    let events = state.evaluate(rules, &prediction);
    let summary = Summary {
        time: prediction.now,
        total: prediction.selected_ids.len(),
        available: prediction.available_count,
        balance: Balance {
            estimated: prediction.count + prediction.exhausted,
            current: (prediction.count + prediction.exhausted > 0).then_some(prediction.current),
            weekly: (prediction.week_count > 0).then_some(prediction.weekly),
            snapshot_time: Some(prediction.now),
        },
    };
    let messages = events
        .iter()
        .map(|event| config.settings.templates.quota(event, &summary))
        .collect::<Result<Vec<_>, _>>()?;
    // 先以版本写入本轮判断，再交给外部渠道。中断后展示待确认，避免未知结果被重复发送
    state.sending |= !messages.is_empty();
    let version = host::save(host, "quota-alerts", json!(state), version).await?;
    if messages.is_empty() {
        return Ok(());
    }
    state.results.clear();
    for message in messages {
        for channel in config.settings.channels() {
            let mut result = config.secrets.send(host, channel, &message).await;
            // 同一轮两个阈值可能同时变化，只记录内置规则名称和状态，不保存用户模板正文
            result.message = format!(
                "{}{} · {}",
                message["rule"], message["status"], result.message
            );
            state.results.push(result);
        }
    }
    state.sending = false;
    host::save(host, "quota-alerts", json!(state), Some(version)).await?;
    let fields = json!({
        "as_of_ms": state.checked,
        "events": events.len(),
        "failed": state.results.iter().filter(|r| !r.success).count()
    });
    host.call(
        "host.log",
        json!({"event":"quota_forecast.alert","level":"info","fields":fields}),
        vec![],
    )
    .await
    .map_err(|e| e.into_plugin_fault())?;
    Ok(())
}
