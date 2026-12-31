# huimian（灰面鵟鷹）v0.1.1

![灰面鵟鷹 huimian Logo](docs/huimian-logo.png)

![灰面鵟鷹 huimian Hero](docs/huimian-hero.jpg)

台灣野生動物 PostgreSQL 19 擴充系列第 37 號。

PostgreSQL 19 的擴充，用純 Rust（pgrx 0.19.5）寫成。它在「每位顧客一列」的陣列上計算顧客行為指標：距上次購買天數、期間內次數與金額、購買間隔、是否回購、流失風險、RFM 打分，以及跨顧客的回購率。不需要任何其他擴充。

灰面鵟鷹是台灣秋季的過境猛禽，每年秋天都會回到同一個地方。顧客一次又一次回來購買，就是回購，所以用牠命名。

## 定位與輸入慣例

灰面鵟鷹只吃每位顧客一列的陣列，不綁定訂單表的格式，也不讀取任何資料表。

- `ts timestamptz[]`：該顧客的購買時間，必須由小到大排序（允許相同時間）。未排序會報錯。
- `amt numeric[]`：對應的金額，與 `ts` 等長，保留 numeric 的完整精度。
- `as_of timestamptz`：觀察時點，**必填**。函式不會自己使用 `now()`，同一個時點永遠得到同一個結果，可以重現。
- 期間一律是 **`[since, as_of)`**：含 `since`，不含 `as_of`。等於 `as_of` 的購買不算在內。
- `ts` 或 `amt` 含 NULL 元素、多維陣列、兩者長度不同，都會報錯（22023）。
- 所有函式都是 IMMUTABLE、PARALLEL SAFE；除了聚合的支援函式外都是 STRICT。
- 天數以 86400 秒為一天計算。

## 函式

| 函式 | 說明 |
|---|---|
| `hm_recency_days(ts, as_of)` → `float8` | 距 `as_of` 之前最近一次購買的天數；之前沒有購買時回傳 NULL |
| `hm_frequency(ts, since, as_of)` → `integer` | `[since, as_of)` 內的購買次數 |
| `hm_monetary(ts, amt, since, as_of)` → `numeric` | `[since, as_of)` 內的金額加總 |
| `hm_intervals(ts)` → `float8[]` | 相鄰兩次購買的間隔（天） |
| `hm_interval_stats(ts)` → `(mean_days, median_days, stddev_days)` | 間隔的平均、中位數、樣本標準差（同 `stddev_samp`，只有一個間隔時為 NULL） |
| `hm_is_repeat(ts, since, as_of, min_n integer DEFAULT 2)` → `boolean` | 期間內購買次數是否達到 `min_n` |
| `hm_churn_risk(ts, as_of, k float8 DEFAULT 2.0)` → `float8` | 距上次購買天數 ÷ 自身平均間隔 ÷ k；大於等於 1 表示已超過自身平均間隔的 k 倍。`as_of` 前少於兩次購買或平均間隔為 0 時回傳 NULL |
| `hm_rfm_score(r, f, m, r_cuts, f_cuts, m_cuts)` → `integer[]` | 依使用者給的切點打 R、F、M 分數，回傳 `{r_score, f_score, m_score}` |
| `hm_repurchase_rate_agg(ts, since, as_of)` → `float8` | 聚合。期間內購買 2 次以上的顧客數 ÷ 期間內購買 1 次以上的顧客數；沒有顧客購買時回傳 NULL |

`hm_monetary` 用二分搜尋在已排序的時間陣列上找到期間的起點與終點，只加總這一段，不必把陣列展開成一列一筆。

### RFM 切點

每組切點必須剛好 4 個，由小到大排序，因此分成 5 級。值剛好等於某個切點時，歸入較高的一級。R 是距上次購買天數，越小越好，所以分數反向：

- R 分數 = 5 −（嚴格小於 r 的切點數）
- F 分數 = 1 +（嚴格小於 f 的切點數）
- M 分數 = 1 +（嚴格小於 m 的切點數）

## 範例

以下範例在 TimeZone 為 UTC 的環境執行。沒有寫時區的時間字串會依工作階段的 TimeZone 解讀，例如在 Asia/Taipei 下，陣列裡的 `2026-02-01` 和參數 `2026-02-01+00` 相差 8 小時，期間邊界的結果會不同。

```sql
SET timezone = 'UTC';
CREATE EXTENSION huimian;

SELECT hm_recency_days('{2026-12-21 18:00+08}'::timestamptz[], '2026-12-31 18:00+08');
-- 10

-- 期間 [2026-02-01, 2026-03-01)：02-01 算入，03-01 不算
SELECT hm_frequency('{2026-01-01, 2026-02-01, 2026-03-01, 2026-04-01}'::timestamptz[],
                    '2026-02-01+00', '2026-03-01+00');
-- 1
SELECT hm_monetary('{2026-01-01, 2026-02-01, 2026-03-01, 2026-04-01}'::timestamptz[],
                   '{1.10, 2.20, 4.40, 8.80}'::numeric[],
                   '2026-02-01+00', '2026-03-01+00');
-- 2.20

SELECT hm_intervals('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[]);
-- {2,6}
SELECT * FROM hm_interval_stats('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[]);
--  mean_days | median_days |    stddev_days
-- -----------+-------------+--------------------
--          4 |           4 | 2.8284271247461903

SELECT hm_is_repeat('{2026-02-01, 2026-03-01}'::timestamptz[], '2026-02-01+00', '2026-03-01+00');
-- f

-- 最後一次 01-09，平均間隔 4 天，as_of 01-17：8 / 4 / 2 = 1
SELECT hm_churn_risk('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[], '2026-01-17+00');
-- 1

SELECT hm_rfm_score(10, 3, 500, '{7,14,30,90}', '{1,2,4,8}', '{100,300,500,1000}');
-- {4,3,3}

SELECT hm_repurchase_rate_agg(t, '2026-01-01+00', '2026-02-01+00')
FROM (VALUES ('{2026-01-02, 2026-01-05}'::timestamptz[]), ('{2026-01-03}'), ('{2025-01-01}')) v(t);
-- 0.5

-- 未排序會報錯
SELECT hm_frequency('{2026-02-01, 2026-01-01}'::timestamptz[], '2026-01-01+08', '2026-12-31+08');
-- ERROR:  huimian: ts is not sorted ascending (position 2)
```

一位顧客一列的陣列表，可以直接算出每位顧客的指標：

```sql
SELECT customer_id,
       hm_recency_days(ts, as_of)                                   AS recency,
       hm_frequency(ts, as_of - interval '90 days', as_of)          AS freq_90d,
       hm_monetary(ts, amt, as_of - interval '90 days', as_of)      AS money_90d,
       hm_is_repeat(ts, as_of - interval '365 days', as_of)         AS repeat_1y,
       hm_churn_risk(ts, as_of)                                    AS churn
FROM customer_arrays,
     (SELECT timestamptz '2026-12-31 00:00+08' AS as_of) AS p;
```

## 驗證

在 Rocky2 的 PostgreSQL 19 上，每個指標都和純 SQL 參考解全量比對：

| 資料 | 規模 | 結果 |
|---|---|---|
| `ec_bench` 小量 | 1 萬位顧客，300,511 筆訂單 | 0 差異 |
| 長歷史 | 1 萬位顧客，5 年共 5,993,230 筆訂單 | 0 差異 |

原始碼內的 `pg_test` 6 項全部通過（空陣列、單次購買、未排序報錯、長度不符報錯、期間邊界、間隔統計與流失、RFM、回購率聚合）。

## 效能：請搭配分層陣列使用

長歷史資料（1 萬位顧客、5 年、約 600 萬筆訂單）上的量測：

| 做法 | 近 90 天點查（tps） | BI 近 90 天（ms） | BI 近 1 年（ms） | BI 近 2 年（ms） |
|---|---|---|---|---|
| 訂單表，走索引 | 113,309 | 68.7 | 278.3 | 638.7 |
| 全期陣列，SQL `unnest` 展開 | 32,786 | 918.0 | 944.9 | 980.8 |
| 全期陣列，huimian | 96,753 | 270.1 | 339.4 | 455.5 |
| 分層陣列（90d／1y／2y／all）＋石虎 | 230,570 | 7.7 | 17.5 | 41.2 |

- huimian 在全期陣列上比 SQL `unnest` 快很多：點查約 3 倍，BI 約 2 到 3 倍。計算留在 C 函式（Rust）裡，不必把陣列展開成 600 萬列。
- 但全期陣列的近 90 天查詢仍慢於訂單表索引：每次都要把整段歷史陣列從 TOAST 讀回來，而索引只讀最近那一段。
- 分層陣列把近 90 天、1 年、2 年各自存成較短的陣列欄位，直接存在主列，不進 TOAST，也不必篩選。這是最快的做法。
- 所以 **huimian 應搭配分層陣列使用**：查近 90 天就傳 `90d_arr`，查近 1 年就傳 `1y_arr`，以此類推。上表 huimian 一列是全期陣列的數字，不是搭配分層陣列後的數字。

## 與石虎、in-memory 表、分層陣列的搭配

- **聚合成陣列**：用 PostgreSQL 的 `array_agg` 把訂單明細聚合成每位顧客一列的陣列。
- **石虎（[shihu](https://github.com/bunko666-cloud/shihu)）**：從陣列算出總額、平均、最小、最大等統計，存成預先計算的欄位。這些欄位是一般的數字欄位，可以直接匯出成 CSV 給 Excel 使用。
- **分層陣列**：同一列保存 `90d_arr`、`1y_arr`、`2y_arr`、`all_arr`，近期查詢只讀短陣列。
- **每晚結算**：這類陣列表不在白天逐筆更新。每晚排程整批重建，白天只讀；優惠計算只看到截止日為止的快照，不算當天交易，所以同一天的結果固定。截止日預設是昨天，可以往前推。
- **in-memory 表（之後規劃，尚未實作）**：規劃讓這些陣列與預先計算的欄位常駐記憶體。灰面鵟鷹只吃陣列，之後若換成 in-memory 表也不必修改。
- **灰面鵟鷹**：在陣列上算回購、RFM 與流失。

## 安裝

需要 PostgreSQL 19。可以從 [GitHub Release](https://github.com/bunko666-cloud/huimian/releases) 下載 `huimian-v0.1.1-pg19-linux-x86_64.tar.gz`（附 sha256），解開後依 PostgreSQL 的目錄結構複製；或自己建置：

```sh
cargo install --locked cargo-pgrx --version 0.19.5
cargo pgrx init --pg19=$(which pg_config)
cargo pgrx install --release --pg-config $(which pg_config)
```

```sql
CREATE EXTENSION huimian;
```

擴充不是 relocatable，而且 `superuser = true`，需要超級使用者安裝。

## 測試

```sh
cargo pgrx test pg19
```

## 授權

MIT。作者與維護者：kanazawa bunko（bunko666-cloud）。RustBoy 協助實作與測試。
