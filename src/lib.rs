//! 灰面鵟鷹 huimian 0.1.0 — customer behaviour analytics on per-customer arrays.
//! Inputs: ts timestamptz[] (non-decreasing), amt numeric[] (same length), as_of timestamptz.
//! All functions IMMUTABLE, PARALLEL SAFE, STRICT. Interval convention: [since, as_of).

use pgrx::prelude::*;
use pgrx::{AnyNumeric, Array};

::pgrx::pg_module_magic!(name, version);

#[cfg(any(test, feature = "pg_test"))]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    #[must_use]
    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![]
    }
}

const USEC_PER_DAY: f64 = 86_400_000_000.0;

fn fail(msg: &str) -> ! {
    pgrx::pg_sys::panic::ErrorReport::new(
        PgSqlErrorCode::ERRCODE_INVALID_PARAMETER_VALUE,
        format!("huimian: {msg}"),
        "huimian",
    )
    .report(pgrx::PgLogLevel::ERROR);
    unreachable!("an ERROR report does not return")
}

fn ts_i64(t: TimestampWithTimeZone) -> i64 {
    if !t.is_finite() {
        fail("infinite timestamptz is not supported");
    }
    t.into_inner()
}

// One-dimensionality is enforced by the SQL wrappers at the end of this file:
// pgrx 0.19.5 does not expose the ArrayType pointer, so the wrappers call
// array_ndims() before delegating to the Rust functions.
fn check_1d<T>(_a: &Array<T>, _what: &str) {}

/// Extract ts as microseconds, checking 1-D, no NULL elements, non-decreasing order.
fn load_ts(ts: &Array<TimestampWithTimeZone>) -> Vec<i64> {
    check_1d(ts, "ts");
    let mut out: Vec<i64> = Vec::with_capacity(ts.len());
    for (i, v) in ts.iter().enumerate() {
        let v = match v {
            Some(v) => ts_i64(v),
            None => fail(&format!("ts contains NULL at position {}", i + 1)),
        };
        if let Some(&prev) = out.last() {
            if v < prev {
                fail(&format!("ts is not sorted ascending (position {})", i + 1));
            }
        }
        out.push(v);
    }
    out
}

fn check_amt(ts_len: usize, amt: &Array<AnyNumeric>) {
    check_1d(amt, "amt");
    if amt.len() != ts_len {
        fail(&format!(
            "ts and amt must have the same length ({} vs {})",
            ts_len,
            amt.len()
        ));
    }
    if amt.contains_nulls() {
        fail("amt contains NULL");
    }
}

/// first index with ts[i] >= x
fn lower_bound(ts: &[i64], x: i64) -> usize {
    ts.partition_point(|&t| t < x)
}

/// [lo, hi) = indices with since <= ts < as_of
fn window(
    ts: &[i64],
    since: TimestampWithTimeZone,
    as_of: TimestampWithTimeZone,
) -> (usize, usize) {
    let s = ts_i64(since);
    let a = ts_i64(as_of);
    if s > a {
        fail("since must be <= as_of");
    }
    let lo = lower_bound(ts, s);
    let hi = lower_bound(ts, a);
    (lo, hi.max(lo))
}

/// index of last element with ts < as_of, if any
fn last_before(ts: &[i64], as_of: i64) -> Option<usize> {
    let hi = lower_bound(ts, as_of);
    if hi == 0 {
        None
    } else {
        Some(hi - 1)
    }
}

// ---------------------------------------------------------------- 1
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_recency_days(ts: Array<TimestampWithTimeZone>, as_of: TimestampWithTimeZone) -> Option<f64> {
    let v = load_ts(&ts);
    let a = ts_i64(as_of);
    last_before(&v, a).map(|i| (a - v[i]) as f64 / USEC_PER_DAY)
}

// ---------------------------------------------------------------- 2
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_frequency(
    ts: Array<TimestampWithTimeZone>,
    since: TimestampWithTimeZone,
    as_of: TimestampWithTimeZone,
) -> i32 {
    let v = load_ts(&ts);
    let (lo, hi) = window(&v, since, as_of);
    (hi - lo) as i32
}

// ---------------------------------------------------------------- 3
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_monetary(
    ts: Array<TimestampWithTimeZone>,
    amt: Array<AnyNumeric>,
    since: TimestampWithTimeZone,
    as_of: TimestampWithTimeZone,
) -> AnyNumeric {
    let v = load_ts(&ts);
    check_amt(v.len(), &amt);
    let (lo, hi) = window(&v, since, as_of);
    let mut sum = AnyNumeric::from(0i32);
    // Sequential iterator: Array::get(i) walks varlena elements from the start
    // (O(i) each), which made window sums quadratic.
    for (i, a) in amt.iter().enumerate() {
        if i >= hi {
            break;
        }
        if i >= lo {
            sum += a.expect("amt element"); // checked above: no NULL elements
        }
    }
    sum
}

// ---------------------------------------------------------------- 4
fn intervals_of(v: &[i64]) -> Vec<f64> {
    v.windows(2)
        .map(|w| (w[1] - w[0]) as f64 / USEC_PER_DAY)
        .collect()
}

#[pg_extern(immutable, strict, parallel_safe)]
fn hm_intervals(ts: Array<TimestampWithTimeZone>) -> Vec<f64> {
    let v = load_ts(&ts);
    intervals_of(&v)
}

// ---------------------------------------------------------------- 5
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_interval_stats(
    ts: Array<TimestampWithTimeZone>,
) -> TableIterator<
    'static,
    (
        name!(mean_days, Option<f64>),
        name!(median_days, Option<f64>),
        name!(stddev_days, Option<f64>),
    ),
> {
    let v = load_ts(&ts);
    let mut iv = intervals_of(&v);
    let n = iv.len();
    if n == 0 {
        return TableIterator::once((None, None, None));
    }
    let mean = iv.iter().sum::<f64>() / n as f64;
    iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = if n % 2 == 1 {
        iv[n / 2]
    } else {
        (iv[n / 2 - 1] + iv[n / 2]) / 2.0
    };
    // sample standard deviation (n-1), like stddev_samp; NULL when only one interval
    let sd = if n < 2 {
        None
    } else {
        let ss: f64 = iv.iter().map(|x| (x - mean) * (x - mean)).sum();
        Some((ss / (n - 1) as f64).sqrt())
    };
    TableIterator::once((Some(mean), Some(median), sd))
}

// ---------------------------------------------------------------- 6
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_is_repeat(
    ts: Array<TimestampWithTimeZone>,
    since: TimestampWithTimeZone,
    as_of: TimestampWithTimeZone,
    min_n: default!(i32, 2),
) -> bool {
    if min_n < 1 {
        fail("min_n must be >= 1");
    }
    let v = load_ts(&ts);
    let (lo, hi) = window(&v, since, as_of);
    (hi - lo) as i64 >= min_n as i64
}

// ---------------------------------------------------------------- 7
#[pg_extern(immutable, strict, parallel_safe)]
fn hm_churn_risk(
    ts: Array<TimestampWithTimeZone>,
    as_of: TimestampWithTimeZone,
    k: default!(f64, 2.0),
) -> Option<f64> {
    if !k.is_finite() || k <= 0.0 {
        fail("k must be a positive finite number");
    }
    let v = load_ts(&ts);
    let a = ts_i64(as_of);
    let last = last_before(&v, a)?;
    let n = last + 1; // purchases strictly before as_of
    if n < 2 {
        return None;
    }
    let mean_iv = (v[last] - v[0]) as f64 / (n - 1) as f64;
    if mean_iv == 0.0 {
        return None;
    }
    let recency = (a - v[last]) as f64;
    Some(recency / mean_iv / k)
}

// ---------------------------------------------------------------- 8
fn check_cuts_len(n: usize, what: &str) {
    if n != 4 {
        fail(&format!("{what} must have exactly 4 cut points (got {n})"));
    }
}

fn cuts_f64(c: &Array<f64>, what: &str) -> Vec<f64> {
    check_1d(c, what);
    let mut out = Vec::with_capacity(c.len());
    for v in c.iter() {
        match v {
            Some(x) if x.is_finite() => out.push(x),
            _ => fail(&format!("{what} contains NULL or non-finite value")),
        }
    }
    check_cuts_len(out.len(), what);
    if out.windows(2).any(|w| w[1] < w[0]) {
        fail(&format!("{what} must be sorted ascending"));
    }
    out
}

/// number of cuts strictly below x (0..4); a value equal to a cut goes to the upper bin
fn bin_above<T: PartialOrd>(cuts: &[T], x: &T) -> i32 {
    cuts.iter().filter(|c| *c < x).count() as i32
}

#[pg_extern(immutable, strict, parallel_safe)]
fn hm_rfm_score(
    r: f64,
    f: i32,
    m: AnyNumeric,
    r_cuts: Array<f64>,
    f_cuts: Array<i32>,
    m_cuts: Array<AnyNumeric>,
) -> Vec<i32> {
    if !r.is_finite() {
        fail("r must be finite");
    }
    let rc = cuts_f64(&r_cuts, "r_cuts");
    check_1d(&f_cuts, "f_cuts");
    let mut fc: Vec<i32> = Vec::new();
    for v in f_cuts.iter() {
        match v {
            Some(x) => fc.push(x),
            None => fail("f_cuts contains NULL"),
        }
    }
    check_cuts_len(fc.len(), "f_cuts");
    if fc.windows(2).any(|w| w[1] < w[0]) {
        fail("f_cuts must be sorted ascending");
    }
    check_1d(&m_cuts, "m_cuts");
    if m_cuts.contains_nulls() {
        fail("m_cuts contains NULL");
    }
    let mut mc: Vec<AnyNumeric> = Vec::new();
    for v in m_cuts.iter() {
        mc.push(v.expect("checked"));
    }
    check_cuts_len(mc.len(), "m_cuts");
    if mc.windows(2).any(|w| w[1] < w[0]) {
        fail("m_cuts must be sorted ascending");
    }
    // recency: smaller is better -> 5 - bin
    let rs = 5 - bin_above(&rc, &r);
    let fs = 1 + bin_above(&fc, &f);
    let ms = 1 + bin_above(&mc, &m);
    vec![rs, fs, ms]
}

// ---------------------------------------------------------------- 9 aggregate
#[derive(Copy, Clone, Default, serde::Serialize, serde::Deserialize)]
struct RepurchaseState {
    buyers: i64,
    repeaters: i64,
}

fn decode_state(s: Option<pgrx::JsonB>) -> RepurchaseState {
    match s {
        Some(pgrx::JsonB(v)) => serde_json::from_value(v).unwrap_or_default(),
        None => RepurchaseState::default(),
    }
}

fn encode_state(s: RepurchaseState) -> Option<pgrx::JsonB> {
    Some(pgrx::JsonB(serde_json::to_value(s).unwrap()))
}

#[pg_extern(immutable, parallel_safe)]
fn hm_repurchase_state(
    state: Option<pgrx::JsonB>,
    ts: Option<Array<TimestampWithTimeZone>>,
    since: Option<TimestampWithTimeZone>,
    as_of: Option<TimestampWithTimeZone>,
) -> Option<pgrx::JsonB> {
    let mut st = decode_state(state);
    if let (Some(ts), Some(since), Some(as_of)) = (ts, since, as_of) {
        let v = load_ts(&ts);
        let (lo, hi) = window(&v, since, as_of);
        let n = hi - lo;
        if n >= 1 {
            st.buyers += 1;
        }
        if n >= 2 {
            st.repeaters += 1;
        }
    }
    encode_state(st)
}

#[pg_extern(immutable, parallel_safe)]
fn hm_repurchase_combine(a: Option<pgrx::JsonB>, b: Option<pgrx::JsonB>) -> Option<pgrx::JsonB> {
    let (x, y) = (decode_state(a), decode_state(b));
    encode_state(RepurchaseState {
        buyers: x.buyers + y.buyers,
        repeaters: x.repeaters + y.repeaters,
    })
}

#[pg_extern(immutable, strict, parallel_safe)]
fn hm_repurchase_final(state: pgrx::JsonB) -> Option<f64> {
    let st = decode_state(Some(state));
    if st.buyers == 0 {
        None
    } else {
        Some(st.repeaters as f64 / st.buyers as f64)
    }
}

pgrx::extension_sql!(
    r#"
CREATE AGGREGATE hm_repurchase_rate_agg(timestamptz[], timestamptz, timestamptz) (
    SFUNC = hm_repurchase_state,
    STYPE = jsonb,
    COMBINEFUNC = hm_repurchase_combine,
    FINALFUNC = hm_repurchase_final,
    INITCOND = '{"buyers":0,"repeaters":0}',
    PARALLEL = SAFE
);
COMMENT ON AGGREGATE hm_repurchase_rate_agg(timestamptz[], timestamptz, timestamptz) IS
  'share of customers with >= 2 purchases in [since, as_of) among customers with >= 1 purchase in [since, as_of)';
"#,
    name = "hm_repurchase_rate_agg",
    requires = [
        hm_repurchase_state,
        hm_repurchase_combine,
        hm_repurchase_final
    ]
);

// ---------------------------------------------------------------- SQL wrappers: reject multi-dimensional arrays
pgrx::extension_sql!(
    r#"
CREATE FUNCTION hm_check_1d(a anyarray, what text) RETURNS void
IMMUTABLE PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    IF a IS NOT NULL AND array_ndims(a) > 1 THEN
        RAISE EXCEPTION 'huimian: % must be a one-dimensional array', what
            USING ERRCODE = 'invalid_parameter_value';
    END IF;
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_recency_days';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_recency_days_rs', sig);
END
$rn$;
CREATE FUNCTION hm_recency_days(ts timestamptz[], as_of timestamptz) RETURNS float8
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_recency_days_rs(ts, as_of);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_frequency';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_frequency_rs', sig);
END
$rn$;
CREATE FUNCTION hm_frequency(ts timestamptz[], since timestamptz, as_of timestamptz) RETURNS integer
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_frequency_rs(ts, since, as_of);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_monetary';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_monetary_rs', sig);
END
$rn$;
CREATE FUNCTION hm_monetary(ts timestamptz[], amt numeric[], since timestamptz, as_of timestamptz) RETURNS numeric
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    PERFORM hm_check_1d(amt, 'amt');
    RETURN hm_monetary_rs(ts, amt, since, as_of);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_intervals';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_intervals_rs', sig);
END
$rn$;
CREATE FUNCTION hm_intervals(ts timestamptz[]) RETURNS float8[]
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_intervals_rs(ts);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_interval_stats';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_interval_stats_rs', sig);
END
$rn$;
CREATE FUNCTION hm_interval_stats(ts timestamptz[], OUT mean_days float8, OUT median_days float8, OUT stddev_days float8)
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    SELECT s.mean_days, s.median_days, s.stddev_days INTO mean_days, median_days, stddev_days
    FROM hm_interval_stats_rs(ts) s;
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_is_repeat';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_is_repeat_rs', sig);
END
$rn$;
CREATE FUNCTION hm_is_repeat(ts timestamptz[], since timestamptz, as_of timestamptz, min_n integer DEFAULT 2) RETURNS boolean
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_is_repeat_rs(ts, since, as_of, min_n);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_churn_risk';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_churn_risk_rs', sig);
END
$rn$;
CREATE FUNCTION hm_churn_risk(ts timestamptz[], as_of timestamptz, k float8 DEFAULT 2.0) RETURNS float8
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_churn_risk_rs(ts, as_of, k);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_rfm_score';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_rfm_score_rs', sig);
END
$rn$;
CREATE FUNCTION hm_rfm_score(r float8, f integer, m numeric, r_cuts float8[], f_cuts integer[], m_cuts numeric[]) RETURNS integer[]
IMMUTABLE STRICT PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(r_cuts, 'r_cuts');
    PERFORM hm_check_1d(f_cuts, 'f_cuts');
    PERFORM hm_check_1d(m_cuts, 'm_cuts');
    RETURN hm_rfm_score_rs(r, f, m, r_cuts, f_cuts, m_cuts);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_repurchase_state';
    EXECUTE format('ALTER FUNCTION %s RENAME TO hm_repurchase_state_rs', sig);
END
$rn$;
CREATE FUNCTION hm_repurchase_state(state jsonb, ts timestamptz[], since timestamptz, as_of timestamptz) RETURNS jsonb
IMMUTABLE PARALLEL SAFE LANGUAGE plpgsql AS $hm$
BEGIN
    PERFORM hm_check_1d(ts, 'ts');
    RETURN hm_repurchase_state_rs(state, ts, since, as_of);
END
$hm$;

DO $rn$
DECLARE sig text;
BEGIN
    SELECT p.oid::regprocedure::text INTO STRICT sig FROM pg_proc p WHERE p.proname = 'hm_repurchase_rate_agg';
    EXECUTE format('DROP AGGREGATE %s', sig);
END
$rn$;
CREATE AGGREGATE hm_repurchase_rate_agg(timestamptz[], timestamptz, timestamptz) (
    SFUNC = hm_repurchase_state,
    STYPE = jsonb,
    COMBINEFUNC = hm_repurchase_combine,
    FINALFUNC = hm_repurchase_final,
    INITCOND = '{"buyers":0,"repeaters":0}',
    PARALLEL = SAFE
);
COMMENT ON AGGREGATE hm_repurchase_rate_agg(timestamptz[], timestamptz, timestamptz) IS
  'share of customers with >= 2 purchases in [since, as_of) among customers with >= 1 purchase in [since, as_of)';
"#,
    name = "hm_wrappers_1d",
    requires = ["hm_repurchase_rate_agg", hm_rfm_score]
);

#[cfg(any(test, feature = "pg_test"))]
#[pgrx::pg_schema]
mod tests {
    use pgrx::prelude::*;

    #[pg_test]
    fn empty_array() {
        let r = Spi::get_one::<f64>(
            "SELECT hm_recency_days('{}'::timestamptz[], '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(r, None);
        let f = Spi::get_one::<i32>(
            "SELECT hm_frequency('{}'::timestamptz[], '2026-01-01+08', '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(f, Some(0));
        let m = Spi::get_one::<String>(
            "SELECT hm_monetary('{}'::timestamptz[], '{}'::numeric[], '2026-01-01+08', '2026-12-31 18:00+08')::text",
        )
        .unwrap();
        assert_eq!(m.as_deref(), Some("0"));
        let iv =
            Spi::get_one::<Vec<Option<f64>>>("SELECT hm_intervals('{}'::timestamptz[])").unwrap();
        assert_eq!(iv, Some(vec![]));
        let st =
            Spi::get_one::<f64>("SELECT s.mean_days FROM hm_interval_stats('{}'::timestamptz[]) s")
                .unwrap();
        assert_eq!(st, None);
        let rep = Spi::get_one::<bool>(
            "SELECT hm_is_repeat('{}'::timestamptz[], '2026-01-01+08', '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(rep, Some(false));
        let ch =
            Spi::get_one::<f64>("SELECT hm_churn_risk('{}'::timestamptz[], '2026-12-31 18:00+08')")
                .unwrap();
        assert_eq!(ch, None);
    }

    #[pg_test]
    fn single_purchase() {
        let r = Spi::get_one::<f64>(
            "SELECT hm_recency_days('{2026-12-21 18:00+08}'::timestamptz[], '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(r, Some(10.0));
        let iv = Spi::get_one::<Vec<Option<f64>>>(
            "SELECT hm_intervals('{2026-12-21 18:00+08}'::timestamptz[])",
        )
        .unwrap();
        assert_eq!(iv, Some(vec![]));
        let ch = Spi::get_one::<f64>(
            "SELECT hm_churn_risk('{2026-12-21 18:00+08}'::timestamptz[], '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(ch, None);
        let f = Spi::get_one::<i32>(
            "SELECT hm_frequency('{2026-12-21 18:00+08}'::timestamptz[], '2026-10-01+08', '2026-12-31 18:00+08')",
        )
        .unwrap();
        assert_eq!(f, Some(1));
        let m = Spi::get_one::<String>(
            "SELECT hm_monetary('{2026-12-21 18:00+08}'::timestamptz[], '{123.45}'::numeric[], '2026-10-01+08', '2026-12-31 18:00+08')::text",
        )
        .unwrap();
        assert_eq!(m.as_deref(), Some("123.45"));
    }

    #[pg_test(error = "huimian: ts is not sorted ascending (position 2)")]
    fn unsorted_errors() {
        Spi::get_one::<i32>(
            "SELECT hm_frequency('{2026-02-01, 2026-01-01}'::timestamptz[], '2026-01-01+08', '2026-12-31+08')",
        )
        .unwrap();
    }

    #[pg_test(error = "huimian: ts and amt must have the same length (2 vs 1)")]
    fn length_mismatch_errors() {
        Spi::get_one::<String>(
            "SELECT hm_monetary('{2026-01-01, 2026-02-01}'::timestamptz[], '{1}'::numeric[], '2026-01-01+08', '2026-12-31+08')::text",
        )
        .unwrap();
    }

    #[pg_test]
    fn boundaries_since_inclusive_asof_exclusive() {
        // points: 01-01, 02-01 (=since), 03-01 (=as_of), 04-01
        let sql_f = "SELECT hm_frequency('{2026-01-01, 2026-02-01, 2026-03-01, 2026-04-01}'::timestamptz[], '2026-02-01+00', '2026-03-01+00')";
        assert_eq!(Spi::get_one::<i32>(sql_f).unwrap(), Some(1));
        let sql_m = "SELECT hm_monetary('{2026-01-01, 2026-02-01, 2026-03-01, 2026-04-01}'::timestamptz[], '{1.10, 2.20, 4.40, 8.80}'::numeric[], '2026-02-01+00', '2026-03-01+00')::text";
        assert_eq!(
            Spi::get_one::<String>(sql_m).unwrap().as_deref(),
            Some("2.20")
        );
        let rp = Spi::get_one::<bool>(
            "SELECT hm_is_repeat('{2026-02-01, 2026-03-01}'::timestamptz[], '2026-02-01+00', '2026-03-01+00')",
        )
        .unwrap();
        assert_eq!(rp, Some(false));
        // as_of equal to the only purchase -> not counted, recency NULL
        let r = Spi::get_one::<f64>(
            "SELECT hm_recency_days('{2026-03-01}'::timestamptz[], '2026-03-01+00')",
        )
        .unwrap();
        assert_eq!(r, None);
        // since == as_of -> empty window
        let f = Spi::get_one::<i32>(
            "SELECT hm_frequency('{2026-01-01, 2026-02-01}'::timestamptz[], '2026-02-01+00', '2026-02-01+00')",
        )
        .unwrap();
        assert_eq!(f, Some(0));
    }

    #[pg_test]
    fn intervals_stats_churn_rfm_agg() {
        let iv = Spi::get_one::<Vec<Option<f64>>>(
            "SELECT hm_intervals('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[])",
        )
        .unwrap();
        assert_eq!(iv, Some(vec![Some(2.0), Some(6.0)]));
        let st = Spi::get_one::<String>(
            "SELECT (s.mean_days, s.median_days, s.stddev_days)::text FROM hm_interval_stats('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[]) s",
        )
        .unwrap();
        assert_eq!(st.as_deref(), Some("(4,4,2.8284271247461903)"));
        // churn: last 01-09, mean interval 4 days, as_of 01-17 -> 8/4/2 = 1
        let ch = Spi::get_one::<f64>(
            "SELECT hm_churn_risk('{2026-01-01, 2026-01-03, 2026-01-09}'::timestamptz[], '2026-01-17+00')",
        )
        .unwrap();
        assert_eq!(ch, Some(1.0));
        let rfm = Spi::get_one::<Vec<Option<i32>>>(
            "SELECT hm_rfm_score(10, 3, 500, '{7,14,30,90}', '{1,2,4,8}', '{100,300,500,1000}')",
        )
        .unwrap();
        // r=10 -> between 7 and 14 -> 4 ; f=3 -> cuts below: 1,2 -> 3 ; m=500 equals cut -> upper bin: below: 100,300 -> 3
        assert_eq!(rfm, Some(vec![Some(4), Some(3), Some(3)]));
        let agg = Spi::get_one::<f64>(
            "SELECT hm_repurchase_rate_agg(t, '2026-01-01+00', '2026-02-01+00') FROM (VALUES ('{2026-01-02, 2026-01-05}'::timestamptz[]), ('{2026-01-03}'), ('{2025-01-01}')) v(t)",
        )
        .unwrap();
        assert_eq!(agg, Some(0.5));
    }
}
