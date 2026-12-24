use gateway_plugin_sdk::{
    PluginFault,
    call::{
        data::{QuotaDetails, QuotaHistoryQuery, QuotaHistorySample, QuotaWindowDetails},
        services::usage::{ScanUsageRecords, UsageReadFilter, UsageReadItem, UsageRecordFilter},
    },
    client::HostClient,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use tokio::sync::Mutex;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
type AccountSeries = Arc<Mutex<HashMap<String, Series>>>;

#[derive(Default)]
pub struct Cache {
    records: HashMap<String, Vec<Record>>,
    observations: HashMap<String, AccountSeries>,
    next_start: i64,
    full_scan: i64,
    as_of: i64,
}

struct Record {
    started: i64,
    completed: i64,
    model: String,
    tokens: Option<u64>,
}

impl Cache {
    pub async fn sync(&mut self, host: &HostClient, now: i64) -> Result<(), PluginFault> {
        // 每天全量重建一次以跟随宿主清理和历史修订。平时覆盖最近一小时及在途请求所在区间。
        let full = now - self.full_scan >= DAY;
        let start = if full { 0 } else { self.next_start };
        let mut reader = host
            .scan_usage_records(ScanUsageRecords {
                filter: UsageReadFilter {
                    records: UsageRecordFilter {
                        start_ms: start,
                        end_ms: now,
                        provider: None,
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
                fresh.entry(id).or_default().push(Record {
                    started: data.started_at_ms,
                    completed,
                    model: data.model.unwrap_or_else(|| "未标明".into()),
                    tokens,
                });
            }
        }
        // 全部批次成功后一次替换，取消或读失败时保留上次完整结果。
        if full {
            self.records = fresh;
            self.observations.clear();
            self.full_scan = now;
        } else {
            for rows in self.records.values_mut() {
                rows.retain(|r| r.started < start);
            }
            for (id, rows) in fresh {
                self.records.entry(id).or_default().extend(rows);
            }
        }
        self.next_start = next;
        self.as_of = now;
        Ok(())
    }

    pub fn account(&mut self, id: &str) -> History {
        let mut history = History {
            now: self.as_of,
            observations: self.observations.entry(id.to_owned()).or_default().clone(),
            ..History::default()
        };
        if let Some(rows) = self.records.get(id) {
            for row in rows {
                let hour = row.completed / HOUR * HOUR;
                let bucket = history
                    .hours
                    .entry((hour, row.model.clone()))
                    .or_insert(Some(0));
                *bucket = bucket.zip(row.tokens).map(|(a, b)| a + b);
                history.events.push((row.completed, row.tokens));
            }
            history.events.sort_unstable_by_key(|e| e.0);
        }
        history
    }
}

#[derive(Default)]
struct Series {
    end: i64,
    readings: Vec<QuotaHistorySample>,
}

#[derive(Default)]
pub struct History {
    now: i64,
    observations: AccountSeries,
    hours: BTreeMap<(i64, String), Option<u64>>,
    events: Vec<(i64, Option<u64>)>,
}

impl History {
    pub async fn report(
        &self,
        host: &HostClient,
        quota: QuotaDetails,
    ) -> Result<Value, PluginFault> {
        let hours: Vec<_> = self
            .hours
            .iter()
            .map(|((time, model), tokens)| (time, model, tokens))
            .collect();
        let mut report =
            json!({"observed":quota.observed_at_ms,"hours":hours,"short":null,"week":null});
        for w in quota.windows {
            // OpenAI 的通用窗口由 codex 标识，专属模型桶不能再加到账号总量中。
            if !w
                .limit_id
                .as_deref()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("codex"))
            {
                continue;
            }
            let key = match w.window_seconds {
                Some(18000) => "short",
                Some(604800) => "week",
                _ => continue,
            };
            let (capacity, count) = self.capacity(host, &quota.account_id, &w).await?;
            let used = if w.limit_reached {
                Some(100.0)
            } else {
                w.used_percent
            };
            report[key] =
                json!({"used":used,"reset":w.reset_at_ms,"capacity":capacity,"samples":count});
        }
        Ok(report)
    }

    async fn capacity(
        &self,
        host: &HostClient,
        id: &str,
        w: &QuotaWindowDetails,
    ) -> Result<(Option<f64>, usize), PluginFault> {
        if self.events.is_empty() {
            return Ok((None, 0));
        }
        // 同一账号的重叠刷新串行合并，其他账号仍可并行。只在整页读取成功后提交缓存。
        let mut cache = self.observations.lock().await;
        let series = cache.entry(w.key.clone()).or_default();
        if series.end >= self.now {
            let end = series
                .readings
                .partition_point(|r| r.observed_at_ms < self.now);
            return Ok(self.estimate(&series.readings[..end]));
        }
        let earliest = self.now - 28 * DAY;
        let start = earliest.max(series.end - HOUR);
        let mut cursor = None;
        let mut samples = Vec::new();
        loop {
            let page = host
                .quota_history(QuotaHistoryQuery {
                    account_id: id.into(),
                    window_key: w.key.clone(),
                    start_ms: start,
                    end_ms: self.now,
                    cursor,
                })
                .await?;
            samples.extend(page.samples);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        series
            .readings
            .retain(|r| (earliest..start).contains(&r.observed_at_ms));
        series.readings.extend(samples.into_iter().rev());
        series.end = self.now;
        Ok(self.estimate(&series.readings))
    }

    fn estimate(&self, samples: &[QuotaHistorySample]) -> (Option<f64>, usize) {
        let Some(mut base) = samples.first() else {
            return (None, 0);
        };
        let mut values = Vec::new();
        for pair in samples.windows(2) {
            let (prev, current) = (&pair[0], &pair[1]);
            // 套餐更换后旧容量失效。周期切换或读数回落只切断当前差分区间。
            if current.plan_type != prev.plan_type {
                values.clear();
            }
            if current.plan_type != prev.plan_type
                || current.reset_at_ms.is_none()
                || current.reset_at_ms != prev.reset_at_ms
                || current.used_percent < prev.used_percent
            {
                base = current;
                continue;
            }
            let delta = current.used_percent - base.used_percent;
            if delta < 5.0 {
                continue;
            }
            let left = self.events.partition_point(|e| e.0 <= base.observed_at_ms);
            let right = self
                .events
                .partition_point(|e| e.0 <= current.observed_at_ms);
            let total: Option<u64> = self.events[left..right].iter().map(|e| e.1).sum();
            if let Some(tokens) = total.filter(|v| *v > 0) {
                values.push((tokens as f64 * 100.0 / delta, delta));
            }
            base = current;
        }
        // 按有效进度加权取中位数，减小上游百分比取整及异常区间的影响。
        values.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut remaining = values.iter().map(|v| v.1).sum::<f64>() / 2.0;
        for &(capacity, weight) in &values {
            remaining -= weight;
            if remaining <= 0.0 {
                return (Some(capacity), values.len());
            }
        }
        (None, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(time: i64, used: f64, reset: i64) -> QuotaHistorySample {
        QuotaHistorySample {
            observed_at_ms: time,
            used_percent: used,
            reset_at_ms: Some(reset),
            plan_type: Some("plus".into()),
        }
    }
    #[test]
    fn capacity_uses_completed_tokens_and_separate_cycles() {
        let history = History {
            events: vec![(1, Some(900)), (2, Some(100)), (3, Some(200)), (5, None)],
            ..History::default()
        };
        let samples = [
            sample(1, 1., 10),
            sample(2, 3., 10),
            sample(3, 7., 10),
            sample(4, 15., 20),
            sample(5, 25., 20),
        ];
        assert_eq!(history.estimate(&samples), (Some(5000.), 1));
    }
}
