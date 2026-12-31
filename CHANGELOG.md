# Changelog

## [0.1.0] - 2026-12-31

### Added
- `hm_recency_days`、`hm_frequency`、`hm_monetary`、`hm_intervals`、`hm_interval_stats`、`hm_is_repeat`、`hm_churn_risk`、`hm_rfm_score`。
- 聚合 `hm_repurchase_rate_agg`。
- 輸入檢查：ts 必須排序、NULL 元素、長度不符、多維陣列、since > as_of 都會報錯。
