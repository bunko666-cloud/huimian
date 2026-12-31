# Changelog

## [0.1.1] - 2027-01-01

### Fixed
- `hm_monetary` 改用循序走訪陣列，不再對每個元素呼叫 `Array::get`（每次從頭走，視窗加總變成二次方）。在 Rocky2（PG 19、1 萬位顧客、長歷史約 600 萬筆明細）上，2027-01-01 以公開 Release 實測，BI 全表計算（90 天／1 年／2 年）由 v0.1.0 的 297.9／945.8／1,644.9 ms 降為 v0.1.1 的 140.3／183.0／239.9 ms；90 天點查（4 個用戶端）由 49,612 tps 升為 85,307 tps。計算結果不變。

### Changed
- CI 拿掉除錯用的 schema dump 步驟。
- 新增 `huimian--0.1.0--0.1.1.sql`，可用 `ALTER EXTENSION huimian UPDATE` 從 0.1.0 升級（SQL 定義不變，只換共享程式庫）。

## [0.1.0] - 2026-12-31

### Added
- `hm_recency_days`、`hm_frequency`、`hm_monetary`、`hm_intervals`、`hm_interval_stats`、`hm_is_repeat`、`hm_churn_risk`、`hm_rfm_score`。
- 聚合 `hm_repurchase_rate_agg`。
- 輸入檢查：ts 必須排序、NULL 元素、長度不符、多維陣列、since > as_of 都會報錯。
