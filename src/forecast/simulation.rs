//! 按账号分摊美元需求，遇到整点或窗口重置时切分结算时段
use super::{Point, WEEK, demand::Model};
use crate::history::HOUR;
use serde_json::Value;

pub struct Bucket {
    pub left: f64,
    pub capacity: f64,
    reset: i64,
    period: i64,
}

impl Bucket {
    pub fn read(window: &Value, now: i64, period: i64) -> Option<Self> {
        let reset = window["reset"].as_i64()?;
        if reset <= now {
            return None;
        }
        Some(Self {
            left: window["remainingUsd"].as_f64()?,
            capacity: window["capacityUsd"].as_f64()?,
            reset,
            period,
        })
    }
}

pub struct Wallet {
    windows: Vec<Bucket>,
    weight: f64,
}

impl Wallet {
    pub fn read(
        row: &Value,
        short: Option<Bucket>,
        week: Option<Bucket>,
        weight: f64,
    ) -> Option<Self> {
        // 双窗历史中缺失的窗口仍可能限制供给，单窗必须由上游确认
        if short.is_none()
            && (!row["short"].is_null()
                || row["shortExpected"] == true
                || row["week"]["confirmed"] != true)
            || week.is_none()
                && (!row["week"].is_null()
                    || row["weekExpected"] == true
                    || row["short"]["confirmed"] != true)
        {
            return None;
        }
        Some(Self {
            windows: short.into_iter().chain(week).collect(),
            weight,
        })
    }

    pub fn balance(&self) -> f64 {
        self.windows
            .iter()
            .map(|b| b.left)
            .fold(f64::INFINITY, f64::min)
    }

    pub fn capacity(&self) -> f64 {
        self.windows
            .iter()
            .map(|b| b.capacity)
            .fold(f64::INFINITY, f64::min)
    }

    pub fn week(&self) -> Option<&Bucket> {
        self.windows.last().filter(|b| b.period == WEEK)
    }
}

fn spend(wallets: &mut [Wallet], mut demand: f64) -> f64 {
    while demand > 0. {
        let mut count = 0;
        let mut total = 0.;
        for wallet in wallets.iter().filter(|w| w.balance() > 0.) {
            count += 1;
            total += wallet.weight;
        }
        if count == 0 {
            break;
        }
        let mut overflow = 0.;
        for wallet in wallets.iter_mut().filter(|w| w.balance() > 0.) {
            let ratio = if total > 0. {
                wallet.weight / total
            } else {
                1. / f64::from(count)
            };
            let share = demand * ratio;
            let used = share.min(wallet.balance());
            for bucket in &mut wallet.windows {
                bucket.left -= used;
            }
            overflow += share - used;
        }
        // 每轮只把触顶账号无法承担的部分转给其他账号
        demand = overflow;
    }
    demand
}

pub fn simulate(wallets: &mut [Wallet], now: i64, model: &Model) -> Option<Vec<Point>> {
    let mut points = Vec::with_capacity(168);
    let mut time = now;
    for index in 1..=168 {
        let end = now + index * HOUR;
        let mut point = Point {
            time: end,
            ..Point::default()
        };
        while time < end {
            let hour = time.div_euclid(HOUR) * HOUR;
            let next = wallets
                .iter()
                .flat_map(|w| &w.windows)
                .map(|b| b.reset)
                .fold(end.min(hour + HOUR), i64::min);
            let amount = model.predict(hour)? * (next - time) as f64 / HOUR as f64;
            point.demand += amount;
            point.gap += spend(wallets, amount);
            time = next;
            // 终点恰逢重置时，小时末余额应包含这次补充
            for bucket in wallets.iter_mut().flat_map(|w| &mut w.windows) {
                if bucket.reset == time {
                    bucket.left = bucket.capacity;
                    bucket.reset += bucket.period;
                    point.resets += 1;
                }
            }
        }
        point.gap = (point.gap * 1e10).round() / 1e10;
        point.available = wallets.iter().map(Wallet::balance).sum();
        point.weekly = wallets
            .iter()
            .filter_map(Wallet::week)
            .map(|b| b.left)
            .sum();
        points.push(point);
    }
    Some(points)
}
