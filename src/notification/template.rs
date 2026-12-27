//! 账号事件和渠道共用同一组变量，变量值只展开一次
use crate::{forecast::Balance, host::invalid};
use gateway_plugin_sdk::PluginFault;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use time::{
    OffsetDateTime,
    macros::{format_description, offset},
};

pub type Variables = BTreeMap<&'static str, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub title: String,
    pub content: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Templates {
    pub abnormal: Template,
    pub recovery: Template,
    pub batch: Template,
}

impl Default for Templates {
    fn default() -> Self {
        let build = |title: &str, text: &str| Template {
            title: title.into(),
            content: format!(
                "{text}\n\n当前可用账号 {{{{availableCount}}}} / {{{{totalCount}}}} 个\n\n预计可用额度 {{{{availableUsd}}}}（估算覆盖 {{{{estimatedCount}}}} 个）\n\n周剩余额度 {{{{weeklyUsd}}}}\n\n额度更新时间 {{{{snapshotTime}}}}\n\n检测时间 {{{{time}}}}"
            ),
        };
        Self {
            abnormal: build(
                "🔴 CPR 账号异常 · {{accountName}}",
                "**{{accountName}}** · {{accountPlan}}\n\n{{reason}}，{{suggestion}}",
            ),
            recovery: build(
                "🟢 CPR 账号已恢复 · {{accountName}}",
                "**{{accountName}}** · {{previousStatus}} → {{status}}",
            ),
            batch: build("CPR 账号状态变化 · {{changedCount}} 个", "{{accountList}}"),
        }
    }
}

pub struct Change {
    pub name: String,
    pub plan: String,
    pub groups: String,
    pub previous: &'static str,
    pub status: &'static str,
    pub reason: &'static str,
    pub suggestion: &'static str,
    pub recovered: bool,
}

pub struct Summary {
    pub time: i64,
    pub total: usize,
    pub available: usize,
    pub balance: Balance,
}

fn stamp(ms: i64) -> String {
    let format = format_description!("[year]-[month]-[day] [hour]:[minute]:[second]");
    OffsetDateTime::from_unix_timestamp(ms / 1000)
        .ok()
        .and_then(|t| t.to_offset(offset!(+8)).format(format).ok())
        .unwrap_or_else(|| "未知".into())
}

fn money(value: Option<f64>) -> String {
    match value {
        Some(v) if v > 0. && v < 0.005 => "<$0.01".into(),
        Some(v) => format!("${v:.2}"),
        None => "暂无法估算".into(),
    }
}

pub fn render(text: &str, vars: &Variables) -> Result<String, PluginFault> {
    let mut rest = text;
    let mut result = String::new();
    while let Some((prefix, next)) = rest.split_once("{{") {
        let (key, tail) = next
            .split_once("}}")
            .ok_or_else(|| invalid("模板变量缺少结束括号"))?;
        result.push_str(prefix);
        result.push_str(
            vars.get(key.trim())
                .ok_or_else(|| invalid("模板包含未知变量"))?,
        );
        rest = tail;
    }
    result.push_str(rest);
    Ok(result)
}

impl Templates {
    pub fn message(&self, changes: &[Change], summary: &Summary) -> Result<Variables, PluginFault> {
        let first = &changes[0];
        let (event, template) = if changes.len() > 1 {
            ("batch", &self.batch)
        } else if first.recovered {
            ("recovery", &self.recovery)
        } else {
            ("abnormal", &self.abnormal)
        };
        let list = changes
            .iter()
            .map(|item| format!("- {} · {} → {}", item.name, item.previous, item.reason))
            .collect::<Vec<_>>()
            .join("\n");
        let balance = &summary.balance;
        let mut vars = Variables::from([
            ("event", event.to_owned()),
            ("accountName", first.name.clone()),
            ("accountPlan", first.plan.clone()),
            ("accountGroups", first.groups.clone()),
            ("previousStatus", first.previous.into()),
            ("status", first.status.into()),
            ("reason", first.reason.into()),
            ("suggestion", first.suggestion.into()),
            ("accountList", list),
            ("changedCount", changes.len().to_string()),
            ("availableCount", summary.available.to_string()),
            ("totalCount", summary.total.to_string()),
            ("estimatedCount", balance.estimated.to_string()),
            ("availableUsd", money(balance.current)),
            ("weeklyUsd", money(balance.weekly)),
            (
                "snapshotTime",
                balance
                    .snapshot_time
                    .map(stamp)
                    .unwrap_or_else(|| "暂无快照".into()),
            ),
            ("time", stamp(summary.time)),
        ]);
        let title = render(&template.title, &vars)?;
        let content = render(&template.content, &vars)?;
        if title.trim().is_empty() || content.trim().is_empty() {
            return Err(invalid("消息标题和正文不能为空"));
        }
        vars.insert("title", title);
        vars.insert("content", content);
        Ok(vars)
    }

    // 预览和测试仅使用示例账号，复用实际发送的渲染入口
    pub fn sample(&self, event: &str) -> Result<Variables, PluginFault> {
        let mut changes = vec![Change {
            name: "Codex-03".into(),
            plan: "Plus".into(),
            groups: "示例组".into(),
            previous: "正常",
            status: "异常",
            reason: "登录凭据已过期或会话已结束",
            suggestion: "请重新授权",
            recovered: false,
        }];
        match event {
            "abnormal" => (),
            "recovery" => {
                let item = &mut changes[0];
                item.previous = item.reason;
                item.reason = "已恢复正常";
                item.status = "正常";
                item.suggestion = "无需处理";
                item.recovered = true;
            }
            "batch" => changes.push(Change {
                name: "Codex-05".into(),
                plan: "Pro".into(),
                groups: "示例组".into(),
                previous: "正常",
                status: "已停用",
                reason: "管理员已停用账号",
                suggestion: "请检查启用设置",
                recovered: false,
            }),
            _ => return Err(invalid("未知消息类型")),
        }
        let time = crate::snapshot::now_ms();
        self.message(
            &changes,
            &Summary {
                time,
                total: 15,
                available: 8,
                balance: Balance {
                    estimated: 7,
                    current: Some(1500.25),
                    weekly: Some(3153.95),
                    snapshot_time: Some(time),
                },
            },
        )
    }
}
