//! 按上海时间训练小时需求，回测时留出最近七天
use super::WEEK;
use crate::history::{DAY, HOUR};
use std::collections::BTreeMap;

const SHANGHAI: i64 = 8 * HOUR;

pub struct History {
    totals: BTreeMap<i64, Option<f64>>,
    today: i64,
    pub tokens: Option<u64>,
}

impl History {
    pub fn new(now: i64) -> Self {
        Self {
            totals: BTreeMap::new(),
            today: (now + SHANGHAI).div_euclid(DAY) * DAY - SHANGHAI,
            tokens: Some(0),
        }
    }

    pub fn add(&mut self, hour: i64, tokens: Option<u64>, usd: Option<f64>) {
        if hour >= self.today {
            self.tokens = self.tokens.zip(tokens).map(|(sum, value)| sum + value);
        }
        let total = self.totals.entry(hour).or_insert(Some(0.));
        *total = total.zip(usd).map(|(sum, value)| sum + value);
    }

    pub fn missing(&self, end: i64, days: i64) -> usize {
        let start = if days == 0 {
            i64::MIN
        } else {
            end - days * DAY
        };
        self.totals
            .range(start..end)
            .filter(|(_, usd)| usd.is_none())
            .count()
    }

    // 留存范围内无请求的小时记零，任意一笔费用缺失则跳过该小时
    fn cost(&self, hour: i64) -> Option<f64> {
        self.totals.get(&hour).copied().unwrap_or(Some(0.))
    }

    pub fn train(&self, end: i64, days: i64) -> Option<Model> {
        let (&first, _) = self.totals.range(..end).find(|(_, usd)| usd.is_some())?;
        let mut start = first;
        if days > 0 {
            start = start.max(end - days * DAY);
        }
        let span = end - start;
        if span < DAY {
            return None;
        }
        let mut model = Model {
            span,
            bins: [(0., 0.); 168],
        };
        let weeks = (span + WEEK - 1) / WEEK;
        for hour in (start..end).step_by(HOUR as usize) {
            let Some(cost) = self.cost(hour) else {
                continue;
            };
            // 以训练截止时间向前划周，近四周权重依次为 4、3、2、1
            let weight = (weeks - (end - HOUR - hour) / WEEK) as f64;
            let key = model.key(hour);
            let (sum, count) = &mut model.bins[key];
            *sum += cost * weight;
            *count += weight;
        }
        Some(model)
    }

    pub fn backtest(&self, end: i64, days: i64) -> Option<f64> {
        let model = self.train(end - WEEK, days)?;
        let mut actual = 0.;
        let mut error = 0.;
        for hour in (end - WEEK..end).step_by(HOUR as usize) {
            let cost = self.cost(hour)?;
            actual += cost;
            error += (model.predict(hour)? - cost).abs();
        }
        (actual > 0.).then(|| 100. * error / actual)
    }
}

pub struct Model {
    span: i64,
    bins: [(f64, f64); 168],
}

impl Model {
    fn key(&self, hour: i64) -> usize {
        // Unix 纪元是周四，以周一为 0。历史不足两周时退到工作日和周末，再退到同小时
        let local = hour + SHANGHAI;
        let day = (local.div_euclid(DAY) + 3).rem_euclid(7);
        let category = if self.span >= 2 * WEEK {
            day
        } else if self.span >= WEEK {
            i64::from(day >= 5)
        } else {
            0
        };
        (category * 24 + local.rem_euclid(DAY) / HOUR) as usize
    }

    pub fn predict(&self, hour: i64) -> Option<f64> {
        let (sum, weight) = self.bins[self.key(hour)];
        (weight > 0.).then(|| sum / weight)
    }
}
