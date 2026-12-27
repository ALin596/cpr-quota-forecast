//! 通知按最新整号状态和最近完整快照估算可用余额
use crate::host::Account;
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
pub struct Balance {
    pub estimated: usize,
    pub current: Option<f64>,
    pub weekly: Option<f64>,
    pub snapshot_time: Option<i64>,
}

fn amount(window: &Value, now: i64) -> Option<f64> {
    if window["reset"].as_i64()? <= now {
        return None;
    }
    let left = window["remainingUsd"].as_f64()?;
    (window["capacityUsd"].is_number() || window["used"] == 100.0).then_some(left)
}

// 与预测概览共用窗口口径。已确认耗尽时即使尚无满额样本，也能确定当前为零
fn available(row: &Value, short: Option<f64>, week: Option<f64>) -> Option<f64> {
    match (short, week) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(0.0), _) | (_, Some(0.0)) => Some(0.0),
        (Some(a), None)
            if row["week"].is_null()
                && row["weekExpected"] != true
                && row["short"]["confirmed"] == true =>
        {
            Some(a)
        }
        (None, Some(b))
            if row["short"].is_null()
                && row["shortExpected"] != true
                && row["week"]["confirmed"] == true =>
        {
            Some(b)
        }
        _ => None,
    }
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
        let week = amount(&row["week"], now);
        if let Some(value) = week {
            *result.weekly.get_or_insert(0.) += value;
        }
        if let Some(value) = available(row, amount(&row["short"], now), week) {
            *result.current.get_or_insert(0.) += value;
            result.estimated += 1;
        }
    }
    result
}
