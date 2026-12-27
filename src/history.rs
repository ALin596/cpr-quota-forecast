//! 按完成时间聚合账号费用与用量，缓存宿主保留的额度观测
mod capacity;
pub use capacity::AccountMemory;

use gateway_plugin_sdk::{
    PluginFault,
    call::{
        data::{QuotaHistoryQuery, QuotaHistorySample},
        services::usage::{
            ScanUsageRecords, UsageCost, UsageReadFilter, UsageReadItem, UsageRecordFilter,
        },
    },
    client::HostClient,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;

pub const HOUR: i64 = 3_600_000;
pub const DAY: i64 = 24 * HOUR;
type AccountSeries = Arc<Mutex<HashMap<String, Series>>>;

#[derive(Default)]
pub struct Cache {
    records: HashMap<String, Vec<Record>>,
    next_start: i64,
    full_scan: i64,
    summaries: HashMap<String, Arc<History>>,
}

#[derive(PartialEq)]
struct Record {
    started: i64,
    completed: i64,
    model: String,
    usage: Usage,
}

#[derive(Clone, Copy, PartialEq)]
struct Usage {
    tokens: Option<u64>,
    usd: Option<f64>,
}

impl Usage {
    const ZERO: Self = Self {
        tokens: Some(0),
        usd: Some(0.),
    };

    // 任一请求缺少计量时，该维度整段未知，避免低估消耗。
    fn add(self, other: Self) -> Self {
        Self {
            tokens: self.tokens.zip(other.tokens).map(|(a, b)| a + b),
            usd: self.usd.zip(other.usd).map(|(a, b)| a + b),
        }
    }
}

impl Cache {
    pub async fn sync(
        &mut self,
        host: &HostClient,
        now: i64,
        rebuild: bool,
    ) -> Result<Value, PluginFault> {
        // 每天全量重建一次以跟随宿主清理和历史修订。平时覆盖最近一小时及在途请求所在区间。
        let full = rebuild || now - self.full_scan >= DAY;
        let start = if full { 0 } else { self.next_start };
        let mut reader = host
            .scan_usage_records(ScanUsageRecords {
                filter: UsageReadFilter {
                    records: UsageRecordFilter {
                        start_ms: start,
                        end_ms: now,
                        provider: Some("openai".into()),
                        model: None,
                        account_ref: None,
                        client_key_ref: None,
                    },
                    routing_group_ref: None,
                },
                batch_size: None,
            })
            .await?;
        let mut fresh = HashMap::<String, Vec<Record>>::new();
        let mut next = now - HOUR;
        while let Some(batch) = reader.next_batch().await? {
            for item in batch.items {
                let UsageReadItem::Record(row) = item else {
                    continue;
                };
                let data = row.data;
                let Some(completed) = data.completed_at_ms.filter(|t| *t < now) else {
                    next = next.min(data.started_at_ms);
                    continue;
                };
                if !row.usage_counted {
                    continue;
                }
                let Some(id) = data.account_ref else { continue };
                // 缓存、推理用量已经含在输入输出内，不能额外累加。
                let t = data.tokens;
                let tokens = t
                    .total_tokens
                    .map(|v| v.get())
                    .or_else(|| Some(t.input_tokens?.get() + t.output_tokens?.get()));
                // 沿用宿主费用快照，避免重复计算缓存和推理费用。
                let usd = match data.cost {
                    UsageCost::Known {
                        amount, currency, ..
                    } if currency.eq_ignore_ascii_case("USD") => amount
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && *v >= 0.),
                    _ => None,
                };
                fresh.entry(id).or_default().push(Record {
                    started: data.started_at_ms,
                    completed,
                    model: data.model.unwrap_or_else(|| "未标明".into()),
                    usage: Usage { tokens, usd },
                });
            }
        }
        // 全部批次成功后一次替换，取消或读失败时保留上次完整结果。
        let mut changed = std::collections::HashSet::new();
        if full {
            self.records = fresh;
            self.summaries.clear();
            self.full_scan = now;
        } else {
            for (id, rows) in &mut self.records {
                let incoming = fresh.remove(id).unwrap_or_default();
                // 覆盖区间内的请求可能刚刚完成或被修订，只有实际差异才使该账号汇总失效。
                if rows
                    .iter()
                    .filter(|r| r.started >= start)
                    .eq(incoming.iter())
                {
                    continue;
                }
                rows.retain(|r| r.started < start);
                rows.extend(incoming);
                changed.insert(id.clone());
            }
            self.records.extend(fresh);
        }
        self.summaries.retain(|id, _| self.records.contains_key(id));
        self.next_start = next;

        for id in self.records.keys() {
            if changed.contains(id) || !self.summaries.contains_key(id) {
                self.summaries
                    .insert(id.clone(), Arc::new(self.aggregate(id)));
            }
        }
        let records = self.records.values().map(Vec::len).sum::<usize>();
        let first = self.records.values().flatten().map(|r| r.completed).min();
        Ok(json!({
            "now":now, "fullScan":self.full_scan,
            "records":records, "start":first
        }))
    }

    pub fn account(&self, id: &str) -> Arc<History> {
        self.summaries.get(id).cloned().unwrap_or_default()
    }

    fn aggregate(&self, id: &str) -> History {
        let mut history = History {
            observations: self
                .summaries
                .get(id)
                .map(|h| h.observations.clone())
                .unwrap_or_default(),
            ..History::default()
        };
        if let Some(rows) = self.records.get(id) {
            for row in rows {
                let hour = row.completed / HOUR * HOUR;
                let bucket = history
                    .hours
                    .entry((hour, row.model.clone()))
                    .or_insert(Usage::ZERO);
                *bucket = bucket.add(row.usage);
                history.events.push((row.completed, row.usage));
            }
            history.events.sort_unstable_by_key(|e| e.0);
        }
        history
    }
}

#[derive(Default)]
struct Series {
    start: i64,
    end: i64,
    readings: Vec<QuotaHistorySample>,
}

#[derive(Default)]
pub struct History {
    observations: AccountSeries,
    hours: BTreeMap<(i64, String), Usage>,
    events: Vec<(i64, Usage)>,
}

impl History {
    fn hours_json(&self) -> Value {
        Value::Array(
            self.hours
                .iter()
                .map(|((hour, model), usage)| json!([hour, model, usage.tokens, usage.usd]))
                .collect(),
        )
    }
}

impl Series {
    async fn load(
        &mut self,
        host: &HostClient,
        id: &str,
        key: &str,
        start: i64,
        now: i64,
    ) -> Result<(), PluginFault> {
        if self.start <= start && self.end >= now {
            return Ok(());
        }
        // 每次同步覆盖最近一小时，全部分页成功后再替换，避免中途失败丢失观测
        // 套餐或窗口边界变化需要更早的历史时，原有增量游标无法覆盖新起点
        let since = if start < self.start {
            start
        } else {
            start.max(self.end - HOUR)
        };
        let mut cursor = None;
        let mut samples = Vec::new();
        loop {
            let page = host
                .quota_history(QuotaHistoryQuery {
                    account_id: id.into(),
                    window_key: key.into(),
                    start_ms: since,
                    end_ms: now,
                    cursor,
                })
                .await?;
            samples.extend(page.samples);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        self.readings
            .retain(|r| (start..since).contains(&r.observed_at_ms));
        self.readings.extend(samples.into_iter().rev());
        self.start = start;
        self.end = now;
        Ok(())
    }
}
