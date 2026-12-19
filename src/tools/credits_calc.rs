//! Kiro 套餐升级费用与积分折算（2026-11-01 起生效的官方规则）。
//!
//! 移植自上游 `src/renderer/src/utils/kiroCredits.ts`。
//!
//! 公式：
//! - 剩余比例   = UTC 本月剩余秒数 / 本月总秒数
//! - 本月折算费 = 整月价 × 剩余比例
//! - 首次减免   = min(整月价, Pro 月价 $20) × 剩余比例（仅首次从 Free 升级）
//! - 预计实付   = max(0, 折算费 − 首次减免)
//! - 本月积分   = 整月积分 × 剩余比例；Free 固定 50，不折算
//! - 试用积分   = 首次升级另送 500，有效期 12 个月，不折算
//! - 每小时减少 = 整月积分（或整月价）× 3600 / 本月总秒数

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// 官方套餐基础定义
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroPlan {
    pub name: &'static str,
    /// 整月价（美元）
    pub price: f64,
    /// 整月积分
    pub credits: f64,
}

/// 2026-11-01 起的各套餐整月价与整月积分
pub const KIRO_PLANS: &[KiroPlan] = &[
    KiroPlan { name: "Kiro Free", price: 0.0, credits: 50.0 },
    KiroPlan { name: "Kiro Pro", price: 20.0, credits: 1000.0 },
    KiroPlan { name: "Kiro Pro+", price: 40.0, credits: 2000.0 },
    KiroPlan { name: "Kiro Pro Max", price: 100.0, credits: 5000.0 },
    KiroPlan { name: "Kiro Power", price: 200.0, credits: 10000.0 },
];

/// 本表规则生效时间：2026-11-01 00:00:00 UTC（毫秒时间戳）
pub const RULES_EFFECTIVE_MS: i64 = 1_793_491_200_000;

/// 首次升级减免基准：Pro 月价（美元）
pub const FIRST_UPGRADE_DISCOUNT: f64 = 20.0;

/// 首次升级另送试用积分及有效期（月）
pub const TRIAL_CREDITS: f64 = 500.0;
pub const TRIAL_VALID_MONTHS: u32 = 12;

/// 默认 USD -> CNY 参考汇率
pub const DEFAULT_USD_CNY_RATE: f64 = 7.25;

/// 单个套餐在指定时刻的折算结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroPlanRow {
    pub name: String,
    pub price: f64,
    pub credits: f64,
    pub free: bool,
    /// 本月折算费（USD）
    pub fee: f64,
    /// 首次升级减免（USD）
    pub discount: f64,
    /// 预计实付（USD）
    pub due: f64,
    /// 本月折算费（CNY）
    pub fee_cny: f64,
    /// 首次升级减免（CNY）
    pub discount_cny: f64,
    /// 预计实付（CNY）
    pub due_cny: f64,
    /// 本月可获套餐积分
    pub month_credits: f64,
    /// 首次升级另送试用积分
    pub trial: f64,
    /// 本月可获积分合计
    pub total_credits: f64,
    /// 本月套餐积分每小时减少
    pub credit_drop_per_hour: f64,
    /// 本月折算费每小时减少（USD）
    pub fee_drop_per_hour: f64,
    /// 本月折算费每小时减少（CNY）
    pub fee_drop_per_hour_cny: f64,
}

/// 整体折算结果
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KiroCreditsResult {
    /// 下月 1 日 00:00 UTC 的毫秒时间戳
    pub end: i64,
    /// 本月剩余秒数
    pub left_sec: f64,
    /// 剩余比例 0.0–1.0
    pub fraction: f64,
    /// 折算所用的 USD->CNY 汇率
    pub usd_cny_rate: f64,
    pub rows: Vec<KiroPlanRow>,
}

/// `now_ms` 所在 UTC 自然月的起止（毫秒时间戳）
pub fn utc_month_range(now_ms: i64) -> (i64, i64) {
    let dt: DateTime<Utc> = Utc
        .timestamp_millis_opt(now_ms)
        .single()
        .unwrap_or_else(Utc::now);
    let y = dt.year();
    let m = dt.month();
    let start = NaiveDate::from_ymd_opt(y, m, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .expect("valid month start")
        .and_utc()
        .timestamp_millis();
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let end = NaiveDate::from_ymd_opt(ny, nm, 1)
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .expect("valid next month start")
        .and_utc()
        .timestamp_millis();
    (start, end)
}

/// 按指定时刻与自定义 USD->CNY 汇率计算各套餐升级费用与积分
pub fn calc_kiro_credits_with_rate(
    now_ms: i64,
    first_upgrade: bool,
    usd_cny_rate: f64,
) -> KiroCreditsResult {
    let (start, end) = utc_month_range(now_ms);
    let total_sec = (end - start) as f64 / 1000.0;
    let left_sec = ((end - now_ms) as f64 / 1000.0).max(0.0);
    let fraction = (left_sec / total_sec).clamp(0.0, 1.0);
    let rate = if usd_cny_rate.is_finite() && usd_cny_rate > 0.0 {
        usd_cny_rate
    } else {
        DEFAULT_USD_CNY_RATE
    };

    let rows = KIRO_PLANS
        .iter()
        .map(|plan| {
            let free = plan.price == 0.0;
            let fee = if free { 0.0 } else { plan.price * fraction };
            let discount = if !free && first_upgrade {
                plan.price.min(FIRST_UPGRADE_DISCOUNT) * fraction
            } else {
                0.0
            };
            let due = (fee - discount).max(0.0);
            let month_credits = if free {
                plan.credits
            } else {
                plan.credits * fraction
            };
            let trial = if !free && first_upgrade {
                TRIAL_CREDITS
            } else {
                0.0
            };
            let credit_drop_per_hour = if free {
                0.0
            } else {
                (plan.credits * 3600.0) / total_sec
            };
            let fee_drop_per_hour = if free {
                0.0
            } else {
                (plan.price * 3600.0) / total_sec
            };

            KiroPlanRow {
                name: plan.name.to_string(),
                price: plan.price,
                credits: plan.credits,
                free,
                fee,
                discount,
                due,
                fee_cny: fee * rate,
                discount_cny: discount * rate,
                due_cny: due * rate,
                month_credits,
                trial,
                total_credits: month_credits + trial,
                credit_drop_per_hour,
                fee_drop_per_hour,
                fee_drop_per_hour_cny: fee_drop_per_hour * rate,
            }
        })
        .collect();

    KiroCreditsResult {
        end,
        left_sec,
        fraction,
        usd_cny_rate: rate,
        rows,
    }
}

/// 按默认参考汇率计算各套餐升级费用与积分
pub fn calc_kiro_credits(now_ms: i64, first_upgrade: bool) -> KiroCreditsResult {
    calc_kiro_credits_with_rate(now_ms, first_upgrade, DEFAULT_USD_CNY_RATE)
}

/// 美元金额格式化（默认 6 位小数）
pub fn format_usd(value: f64, places: usize) -> String {
    format!("${value:.places$}")
}

/// 人民币金额格式化（默认 4 位小数）
pub fn format_cny(value: f64, places: usize) -> String {
    format!("¥{value:.places$}")
}

/// 积分格式化（默认 4 位小数）
pub fn format_credit(value: f64, places: usize) -> String {
    format!("{value:.places$}")
}

/// 剩余秒数拆分为 `(days, "HH:MM:SS")`
pub fn left_parts(seconds: f64) -> (u64, String) {
    let s = if seconds.is_finite() && seconds > 0.0 {
        seconds.floor() as u64
    } else {
        0
    };
    let days = s / 86_400;
    let hours = (s % 86_400) / 3_600;
    let minutes = (s % 3_600) / 60;
    let secs = s % 60;
    (days, format!("{hours:02}:{minutes:02}:{secs:02}"))
}

/// 剩余秒数 →「24 天 10:55:46」
pub fn left_text(seconds: f64) -> String {
    let (days, time) = left_parts(seconds);
    format!("{days} 天 {time}")
}

/// 毫秒时间戳 → UTC 的「2026-12-07 12:00:00」
pub fn utc_text(ms: i64) -> String {
    let dt: DateTime<Utc> = Utc
        .timestamp_millis_opt(ms)
        .single()
        .unwrap_or_else(Utc::now);
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc_ms(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> i64 {
        NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(h, min, s)
            .unwrap()
            .and_utc()
            .timestamp_millis()
    }

    fn approx(a: f64, b: f64, eps: f64) {
        assert!((a - b).abs() < eps, "expected {a} ≈ {b} (eps={eps})");
    }

    #[test]
    fn rules_effective_timestamp_matches_2026_11_01() {
        assert_eq!(RULES_EFFECTIVE_MS, utc_ms(2026, 11, 1, 0, 0, 0));
        assert_eq!(utc_text(RULES_EFFECTIVE_MS), "2026-11-01 00:00:00");
    }

    #[test]
    fn prorated_start_middle_and_near_end_of_month() {
        // Start of November 2026 (30 days): fraction = 1.0
        let start = calc_kiro_credits_with_rate(utc_ms(2026, 11, 1, 0, 0, 0), true, 7.2);
        approx(start.fraction, 1.0, 1e-9);
        assert_eq!(utc_text(start.end), "2026-12-01 00:00:00");
        assert_eq!(start.rows.len(), 5);
        let free = &start.rows[0];
        let pro = &start.rows[1];
        let pro_plus = &start.rows[2];
        let power = &start.rows[4];
        assert!(free.free);
        approx(free.month_credits, 50.0, 1e-9);
        approx(free.due, 0.0, 1e-9);
        approx(pro.fee, 20.0, 1e-9);
        approx(pro.discount, 20.0, 1e-9);
        approx(pro.due, 0.0, 1e-9);
        approx(pro.month_credits, 1000.0, 1e-9);
        approx(pro.trial, 500.0, 1e-9);
        approx(pro.total_credits, 1500.0, 1e-9);
        approx(pro_plus.due, 20.0, 1e-9);
        approx(pro_plus.due_cny, 20.0 * 7.2, 1e-9);
        approx(power.fee, 200.0, 1e-9);
        approx(power.due, 180.0, 1e-9);
        approx(power.credit_drop_per_hour, 10000.0 / (30.0 * 24.0), 1e-9);
        approx(power.fee_drop_per_hour, 200.0 / (30.0 * 24.0), 1e-9);

        // Middle of November 2026: 15 days left out of 30 => fraction = 0.5
        let mid = calc_kiro_credits_with_rate(utc_ms(2026, 11, 16, 0, 0, 0), false, 7.2);
        approx(mid.fraction, 0.5, 1e-9);
        assert_eq!(left_text(mid.left_sec), "15 天 00:00:00");
        approx(mid.rows[1].fee, 10.0, 1e-9);
        approx(mid.rows[1].discount, 0.0, 1e-9);
        approx(mid.rows[1].due, 10.0, 1e-9);
        approx(mid.rows[1].due_cny, 72.0, 1e-9);
        approx(mid.rows[1].month_credits, 500.0, 1e-9);
        approx(mid.rows[1].trial, 0.0, 1e-9);
        approx(mid.rows[1].total_credits, 500.0, 1e-9);
        approx(mid.rows[2].month_credits, 1000.0, 1e-9);

        // Near-end of December 2026 (31 days): 1 hour left
        let near_end = calc_kiro_credits_with_rate(utc_ms(2026, 12, 31, 23, 0, 0), true, 7.2);
        assert_eq!(utc_text(near_end.end), "2027-01-01 00:00:00");
        let expected_frac = 1.0 / (31.0 * 24.0);
        approx(near_end.fraction, expected_frac, 1e-9);
        assert_eq!(left_text(near_end.left_sec), "0 天 01:00:00");
        approx(near_end.rows[1].fee, 20.0 * expected_frac, 1e-9);
        approx(near_end.rows[1].due, 0.0, 1e-9);
        approx(near_end.rows[1].month_credits, 1000.0 * expected_frac, 1e-9);
        approx(near_end.rows[1].total_credits, 1000.0 * expected_frac + 500.0, 1e-9);
        approx(near_end.rows[4].due, 180.0 * expected_frac, 1e-9);
        approx(near_end.rows[4].fee_drop_per_hour_cny, (200.0 / (31.0 * 24.0)) * 7.2, 1e-9);
    }

    #[test]
    fn formatting_helpers_match_expected_precision() {
        assert_eq!(format_usd(1.2345678, 6), "$1.234568");
        assert_eq!(format_cny(12.34, 2), "¥12.34");
        assert_eq!(format_credit(123.45678, 4), "123.4568");
        assert_eq!(left_text(24.0 * 86400.0 + 10.0 * 3600.0 + 55.0 * 60.0 + 46.0), "24 天 10:55:46");
        assert_eq!(left_text(-10.0), "0 天 00:00:00");
    }
}
