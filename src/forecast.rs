//! 页面和后台预警按同一份完整快照与筛选条件计算 168 小时供给、需求和缺口
mod demand;
mod simulation;
#[cfg(test)]
mod tests;

use crate::{
    history::{DAY, HOUR},
    host::{self, Account, Settings},
};
use gateway_plugin_sdk::PluginFault;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use simulation::{Bucket, Wallet};
use std::collections::HashMap;

const WEEK: i64 = 7 * DAY;

#[derive(Default, Serialize)]
pub struct Point {
    pub time: i64,
    pub available: f64,
    weekly: f64,
    demand: f64,
    gap: f64,
    resets: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Prediction {
    pub now: i64,
    pub selected_ids: Vec<String>,
    pub available_count: usize,
    pub current: f64,
    pub weekly: f64,
    pub count: usize,
    pub week_count: usize,
    pub exhausted: usize,
    exhausted_weeks: usize,
    history_count: usize,
    capacity: f64,
    weekly_capacity: f64,
    simulated_weekly_capacity: f64,
    pub points: Vec<Point>,
    demand: Option<f64>,
    wape: Option<f64>,
    today_tokens: Option<u64>,
    missing_hours: usize,
}

fn depleted(window: &Value, now: i64) -> bool {
    window["used"].as_f64() == Some(100.)
        && window["reset"].as_i64().is_some_and(|reset| reset > now)
}

pub fn calculate(view: &Value, settings: &Settings) -> Result<Prediction, PluginFault> {
    let invalid = || host::invalid("额度快照格式异常，请重建历史缓存");
    let now = view["now"].as_i64().ok_or_else(invalid)?;
    let end = now.div_euclid(HOUR) * HOUR;
    let days = i64::from(settings.days);
    let mut history = demand::History::new(now);
    let mut wallets = Vec::new();
    let mut result = Prediction {
        now,
        ..Prediction::default()
    };
    for row in view["accounts"].as_array().ok_or_else(invalid)? {
        let account = Account::deserialize(row).map_err(|_| invalid())?;
        let mut weight = 0.;
        // 供给筛选只影响钱包。全部账号（包括停用和凭据异常）的历史仍参与需求训练
        for entry in row["hours"].as_array().ok_or_else(invalid)? {
            let (hour, model, tokens, usd) =
                <(i64, &str, Option<u64>, Option<f64>)>::deserialize(entry)
                    .map_err(|_| invalid())?;
            if !settings.model.is_empty() && settings.model != model {
                continue;
            }
            history.add(hour, tokens, usd);
            if days == 0 || hour >= now - days * DAY {
                weight += usd.unwrap_or(0.);
            }
        }
        if !settings.scope.includes(&account)
            || (!settings.status.is_empty() && account.enabled != (settings.status == "enabled"))
        {
            continue;
        }
        result.selected_ids.push(account.id);
        if account.enabled && account.status == "normal" {
            result.available_count += 1;
        }
        if account.status == "error" {
            continue;
        }
        let short = Bucket::read(&row["short"], now, 5 * HOUR);
        let week = Bucket::read(&row["week"], now, WEEK);
        // 短窗过期不抹掉有效周余额，周总量和可模拟周容量分开累计
        if let Some(bucket) = &week {
            result.weekly += bucket.left;
            result.weekly_capacity += bucket.capacity;
            result.week_count += 1;
        } else if depleted(&row["week"], now) {
            result.exhausted_weeks += 1;
            result.week_count += 1;
        }
        let Some(wallet) = Wallet::read(row, short, week, weight) else {
            if depleted(&row["short"], now) || depleted(&row["week"], now) {
                result.exhausted += 1;
            }
            continue;
        };
        if ["short", "week"]
            .iter()
            .any(|key| matches!(row[*key]["source"].as_str(), Some("history" | "blended")))
        {
            result.history_count += 1;
        }
        result.current += wallet.balance();
        result.capacity += wallet.capacity();
        if let Some(bucket) = wallet.week() {
            result.simulated_weekly_capacity += bucket.capacity;
        }
        wallets.push(wallet);
    }
    result.count = wallets.len();
    result.today_tokens = history.tokens;
    result.missing_hours = history.missing(end, days);
    result.wape = history.backtest(end, days);
    if let Some(points) = history
        .train(end, days)
        .and_then(|model| simulation::simulate(&mut wallets, now, &model))
    {
        result.demand = Some(points.iter().map(|p| p.demand).sum());
        if result.count > 0 {
            result.points = points;
        }
    }
    Ok(result)
}

#[derive(Default)]
pub struct Balance {
    pub estimated: usize,
    pub current: Option<f64>,
    pub weekly: Option<f64>,
    pub snapshot_time: Option<i64>,
}

pub fn summarize(view: &Value, usable: &[&Account], now: i64) -> Balance {
    let rows: HashMap<_, _> = view["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["id"].as_str()?, row)))
        .collect();
    let mut result = Balance {
        snapshot_time: view["now"].as_i64(),
        ..Balance::default()
    };
    // 整个监控范围都已不可用时可明确供给为零。有可用账号但缺少观测时保留未知
    if usable.is_empty() {
        result.current = Some(0.);
        result.weekly = Some(0.);
        return result;
    }
    for account in usable {
        let Some(row) = rows.get(account.id.as_str()) else {
            continue;
        };
        if row["planType"].as_str() != account.plan_type.as_deref() {
            continue;
        }
        let short = Bucket::read(&row["short"], now, 5 * HOUR);
        let week = Bucket::read(&row["week"], now, WEEK);
        if let Some(bucket) = &week {
            *result.weekly.get_or_insert(0.) += bucket.left;
        } else if depleted(&row["week"], now) {
            result.weekly.get_or_insert(0.);
        }
        if let Some(wallet) = Wallet::read(row, short, week, 0.) {
            *result.current.get_or_insert(0.) += wallet.balance();
            result.estimated += 1;
        } else if depleted(&row["short"], now) || depleted(&row["week"], now) {
            result.current.get_or_insert(0.);
            result.estimated += 1;
        }
    }
    result
}
