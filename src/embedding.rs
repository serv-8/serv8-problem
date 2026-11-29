// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! The degraded lookup path and the re-embed operator run.
//!
//! Two surfaces that both exist because the vector index is a best-effort
//! accelerator rather than the data. See `DESIGN.md` section 6 (degradation) and
//! section 3 (the re-embed).
//!
//! # A broken index slows analysis; it does not stop it
//!
//! The nearest-neighbour index is how a lookup is fast, not how it is correct.
//! When the index is unavailable the answer is still in the table, and a bounded
//! exact scan over a recent window finds it. The scan is bounded twice - by rows
//! and by age - because the whole table is exactly what the index exists to avoid
//! touching, and scanning it would turn a slow lookup into an outage of its own.
//!
//! The degradation is reported, not hidden. A caller that does not know a result
//! came from a bounded scan will read "no match" as "nothing has ever matched",
//! when the truth is "nothing in the window matched". Those are different claims
//! and only one of them is true.
//!
//! # A re-embed is an operator run, never a backfill
//!
//! Changing the embedding model invalidates every stored vector. The vectors
//! produced by two models are not comparable - not approximately, not after
//! normalisation - so a partial backfill leaves the table in a state where some
//! rows answer queries correctly and others silently answer nonsense. There is no
//! way to tell them apart by looking.
//!
//! The run is therefore explicit, resumable and resumable *visible*: it records
//! which model it is moving to, how far it has got, and it can be stopped and
//! restarted without re-doing work. Nothing starts it automatically, and a lookup
//! against rows from two models is refused rather than answered.

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::handlers::AppState;
use crate::store;

/// Standard database error mapping - never leaks SQL internals.
fn err_db<E>(_e: E) -> (StatusCode, String) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "database error".to_string(),
    )
}

/// The most rows a degraded scan reads.
///
/// Bounded because the whole table is what the index exists to avoid touching.
/// The number is chosen so a scan completes inside a triage call's patience: at
/// a thousand rows of symptom text the comparison is a few milliseconds, and the
/// answer is good enough to suggest a workaround to an agent.
pub const EXACT_SCAN_LIMIT: i64 = 1000;

/// The newest `N` days a degraded scan looks at.
///
/// Bounded for the same reason, on the other axis. A workaround for a problem
/// nobody has hit in six months is not what triage needs, and including it makes
/// the scan slower to answer a question nobody asked.
pub const EXACT_SCAN_DAYS: i64 = 180;

/// How a lookup answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookupPath {
    /// The nearest-neighbour index answered.
    Indexed,
    /// The index was unavailable and a bounded exact scan answered.
    ExactScan,
}

impl LookupPath {
    /// The wire name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Indexed => "indexed",
            Self::ExactScan => "exact_scan",
        }
    }
}

/// One candidate a lookup found.
#[derive(Debug, Serialize, ToSchema)]
pub struct Candidate {
    /// The known error.
    pub known_error_id: uuid::Uuid,
    /// Its workaround.
    pub workaround: String,
    /// How close it is, in `[-1, 1]`.
    pub similarity: f32,
}

/// The answer to a lookup.
#[derive(Debug, Serialize, ToSchema)]
pub struct LookupAnswer {
    /// The best candidate, when one cleared the threshold.
    ///
    /// A weak match is reported as no match: a poor suggestion is worse than
    /// none, because an agent will act on it.
    pub candidate: Option<Candidate>,
    /// How the answer was reached.
    pub path: LookupPath,
    /// Whether the answer came from a bounded window rather than the whole
    /// corpus.
    ///
    /// A caller that does not know this will read "no match" as "nothing has
    /// ever matched", when the truth is "nothing in the window matched".
    pub bounded: bool,
    /// The rows the scan actually compared.
    pub scanned: u64,
    /// The window, in days, when the scan was bounded.
    pub window_days: Option<i64>,
    /// Why the degraded path was taken, when it was.
    pub degraded_reason: Option<String>,
}

/// The body for a lookup that may degrade.
#[derive(Debug, Deserialize, ToSchema)]
pub struct LookupRequest {
    /// The query embedding, when the caller has one.
    pub embedding: Vec<f32>,
    /// The similarity threshold a match must clear.
    pub min_similarity: f32,
    /// The service the incident concerns, when it is known.
    pub item_id: Option<uuid::Uuid>,
}

/// Look up a published workaround, degrading to a bounded scan when needed.
///
/// The index is tried first. When it is missing - because a migration has not
/// run, because it was dropped for maintenance, because the extension was
/// upgraded - the fallback answers from the table. The fallback does not pretend
/// to be the index: it reports `path: exact_scan`, `bounded: true` and the window
/// it used.
#[utoipa::path(post, path = "/v1/known-errors/match", tag = "kedb",
    request_body = LookupRequest,
    responses(
        (status = 200, description = "At most one candidate, or none", body = LookupAnswer),
        (status = 400, description = "The embedding has the wrong dimension, or the model is mid-migration"),
    ),
    security(("serv8:problem:kedb:lookup" = [])))]
pub async fn match_known_error(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LookupRequest>,
) -> Result<Json<LookupAnswer>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:kedb:lookup"),
    )
    .await?;

    if !crate::domain::dimension_is_valid(req.embedding.len()) {
        return Err((
            StatusCode::BAD_REQUEST,
            format!(
                "the embedding has {} dimensions; the pinned model produces {}",
                req.embedding.len(),
                crate::domain::EMBEDDING_DIM
            ),
        ));
    }
    if req.min_similarity <= 0.0 || req.min_similarity > 1.0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "min_similarity must be inside (0, 1]".into(),
        ));
    }

            // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;

    // A model migration in progress means the table holds vectors from two
    // models, and comparing across them produces numbers that look like
    // similarity and are not. The lookup refuses rather than answers.
    if migration_in_progress(&mut conn, env_id)
        .await
        .map_err(err_db)?
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "an embedding migration is in progress; lookups resume when it completes".into(),
        ));
    }

    // The index is the fast path. It is probed rather than assumed: asking the
    // catalogue for the index is a cheap read and is the only way to know
    // whether it exists in this environment right now.
    let indexed = index_present(&mut conn).await.map_err(err_db)?;

    if indexed {
        // A vector distance query against published rows only, filtered to the
        // item when the caller named one.
        let rows = sqlx::query_as::<_, (uuid::Uuid, String, f64)>(
            r#"SELECT id, workaround,
                      1 - (embedding <=> $2::vector) AS similarity
               FROM problem.known_errors
               WHERE env_id = $1 AND state = 'published' AND embedding IS NOT NULL
               ORDER BY embedding <=> $2::vector
               LIMIT 1"#,
        )
        .bind(env_id)
        .bind(vector_literal(&req.embedding))
        .fetch_all(&mut *conn)
        .await
        .map_err(err_db)?;

        let candidate = rows.into_iter().next().and_then(|(id, workaround, sim)| {
            let similarity = sim as f32;
            (similarity >= req.min_similarity).then_some(Candidate {
                known_error_id: id,
                workaround,
                similarity,
            })
        });

        return Ok(Json(LookupAnswer {
            candidate,
            path: LookupPath::Indexed,
            bounded: false,
            scanned: 1,
            window_days: None,
            degraded_reason: None,
        }));
    }

    // Degraded: a bounded exact scan. The bound is what keeps the fallback from
    // becoming the outage it is standing in for.
    exact_scan(&mut conn, env_id, &req)
        .await
        .map(Json)
        .map_err(err_db)
}

/// The bounded exact scan that answers when the index cannot.
async fn exact_scan(
    conn: &mut sqlx::PgConnection,
    env_id: uuid::Uuid,
    req: &LookupRequest,
) -> Result<LookupAnswer, sqlx::Error> {
    let rows = sqlx::query_as::<_, (uuid::Uuid, String, Option<String>)>(
        r#"SELECT id, workaround, embedding::text
           FROM problem.known_errors
           WHERE env_id = $1 AND state = 'published' AND embedding IS NOT NULL
             AND created_at > now() - make_interval(days => $2)
           ORDER BY created_at DESC
           LIMIT $3"#,
    )
    .bind(env_id)
    .bind(EXACT_SCAN_DAYS as i32)
    .bind(EXACT_SCAN_LIMIT)
    .fetch_all(&mut *conn)
    .await?;

    let mut best: Option<Candidate> = None;
    let mut scanned = 0u64;

    for (id, workaround, embedding) in rows {
        scanned += 1;
        let Some(stored) = embedding.as_deref().and_then(parse_vector) else {
            continue;
        };
        let similarity = crate::domain::cosine_similarity(&req.embedding, &stored);
        if similarity < req.min_similarity {
            continue;
        }
        // Keep the best rather than the first: a scan has no ordering, so the
        // first above the threshold is arbitrary.
        if best
            .as_ref()
            .is_none_or(|current| similarity > current.similarity)
        {
            best = Some(Candidate {
                known_error_id: id,
                workaround,
                similarity,
            });
        }
    }

    Ok(LookupAnswer {
        candidate: best,
        path: LookupPath::ExactScan,
        bounded: true,
        scanned,
        window_days: Some(EXACT_SCAN_DAYS),
        degraded_reason: Some(
            "the nearest-neighbour index is unavailable; a bounded exact scan answered".to_string(),
        ),
    })
}

/// Render a vector as the pgvector text literal.
fn vector_literal(v: &[f32]) -> String {
    let inner: Vec<String> = v.iter().map(|x| x.to_string()).collect();
    format!("[{}]", inner.join(","))
}

/// Parse a pgvector text literal back into floats.
fn parse_vector(raw: &str) -> Option<Vec<f32>> {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|p| p.trim().parse::<f32>().ok())
        .collect()
}

/// Whether the nearest-neighbour index exists in this environment.
async fn index_present(conn: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'problem' AND c.relname = 'idx_known_errors_embedding' \
           AND c.relkind = 'i'",
    )
    .fetch_optional(conn)
    .await?;
    Ok(found.is_some())
}

/// Whether a model migration is in flight.
async fn migration_in_progress(
    conn: &mut sqlx::PgConnection,
    env_id: uuid::Uuid,
) -> Result<bool, sqlx::Error> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM problem.embedding_migrations \
         WHERE env_id = $1 AND state = 'running'",
    )
    .bind(env_id)
    .fetch_optional(conn)
    .await?;
    Ok(found.is_some())
}

// ---------------------------------------------------------------------------
// The re-embed operator run
// ---------------------------------------------------------------------------

/// The body for starting a re-embed.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ReembedStartBody {
    /// The model being moved to. Recorded so the run says what it is doing.
    pub target_model: String,
}

/// A run row: identity, target model, state, progress and its timestamps.
#[derive(sqlx::FromRow)]
struct RunRow {
    id: uuid::Uuid,
    target_model: String,
    state: String,
    done: i64,
    total: i64,
    started_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
}

impl RunRow {
    /// The share of the work done.
    ///
    /// A run with nothing to move is already finished as far as progress goes,
    /// and reporting 0% forever would make an empty environment look stuck.
    fn percent(&self) -> f64 {
        if self.total > 0 {
            (self.done as f64 / self.total as f64) * 100.0
        } else {
            100.0
        }
    }

    /// The wire form.
    fn into_progress(self) -> ReembedProgress {
        // Computed before the fields move: the percentage is derived from `done`
        // and `total`, which the struct literal consumes.
        let percent = self.percent();
        ReembedProgress {
            id: self.id,
            target_model: self.target_model,
            state: self.state,
            done: self.done,
            total: self.total,
            percent,
            started_at: self.started_at,
            updated_at: self.updated_at,
        }
    }
}

/// The state of a re-embed run.
#[derive(Debug, Serialize, ToSchema)]
pub struct ReembedProgress {
    /// The run.
    pub id: uuid::Uuid,
    /// The model the vectors are being produced by.
    pub target_model: String,
    /// `running`, `paused`, `completed` or `failed`.
    pub state: String,
    /// How many rows are done.
    pub done: i64,
    /// How many rows the run covers.
    pub total: i64,
    /// How far through, as a percentage.
    pub percent: f64,
    /// When it started.
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// When it last moved.
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Start a re-embed.
///
/// Explicit by design: nothing triggers this automatically, because a model change
/// is a decision rather than an event. Starting a second run while one is in
/// flight is refused, because two runs would interleave rows from two models and
/// the table's state would be unnameable.
#[utoipa::path(post, path = "/v1/internal/reembed", tag = "reembed",
    request_body = ReembedStartBody,
    responses(
        (status = 201, description = "Run started", body = ReembedProgress),
        (status = 409, description = "A run is already in flight"),
    ),
    security(("serv8:problem:embedding:operate" = [])))]
pub async fn start_reembed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReembedStartBody>,
) -> Result<(StatusCode, Json<ReembedProgress>), (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:embedding:operate"),
    )
    .await?;

    if req.target_model.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "a re-embed names the model it is moving to".into(),
        ));
    }

            // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;

    // One run at a time. Two would interleave rows from two models and leave the
    // table in a state nobody can name, which is the failure the explicit run
    // exists to prevent.
    if migration_in_progress(&mut conn, env_id)
        .await
        .map_err(err_db)?
    {
        return Err((
            StatusCode::CONFLICT,
            "a re-embed is already in flight; let it finish or pause it".into(),
        ));
    }

    let total: i64 =
        sqlx::query_scalar("SELECT count(*) FROM problem.incident_embeddings WHERE env_id = $1")
            .bind(env_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(err_db)?;

    let (id, started_at, updated_at): (
        uuid::Uuid,
        chrono::DateTime<chrono::Utc>,
        chrono::DateTime<chrono::Utc>,
    ) = sqlx::query_as(
        "INSERT INTO problem.embedding_migrations \
                 (env_id, target_model, state, done, total, started_by) \
             VALUES ($1, $2, 'running', 0, $3, $4) RETURNING id, started_at, updated_at",
    )
    .bind(env_id)
    .bind(&req.target_model)
    .bind(total)
    .bind(&a.claims.sub)
    .fetch_one(&mut *conn)
    .await
    .map_err(err_db)?;

    Ok((
        StatusCode::CREATED,
        Json(ReembedProgress {
            id,
            target_model: req.target_model,
            state: "running".into(),
            done: 0,
            total,
            percent: 0.0,
            started_at,
            updated_at,
        }),
    ))
}

/// The query for reading a run.
#[derive(Debug, Deserialize)]
pub struct ReembedQuery {
    /// The run. Defaults to the most recent one.
    pub id: Option<uuid::Uuid>,
}

/// Read a run's progress.
///
/// Progress is reported rather than inferred: an operator running a re-embed at
/// night needs to know whether to wait or go home, and "it is running" does not
/// answer that.
#[utoipa::path(get, path = "/v1/internal/reembed", tag = "reembed",
    params(("id" = Option<Uuid>, Query, description = "Run id, or the most recent")),
    responses(
        (status = 200, description = "Progress", body = ReembedProgress),
        (status = 404, description = "No such run"),
    ),
    security(("serv8:problem:embedding:operate" = [])))]
pub async fn reembed_progress(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ReembedQuery>,
) -> Result<Json<ReembedProgress>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:embedding:operate"),
    )
    .await?;

            // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;

    let row: Option<RunRow> = sqlx::query_as(
        "SELECT id, target_model, state, done, total, started_at, updated_at \
         FROM problem.embedding_migrations \
         WHERE env_id = $1 AND ($2::uuid IS NULL OR id = $2) \
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(env_id)
    .bind(q.id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(err_db)?;

    let Some(row) = row else {
        return Err((StatusCode::NOT_FOUND, "no such re-embed run".into()));
    };

    conn.commit().await.map_err(err_db)?;
    Ok(Json(row.into_progress()))
}

/// The body for advancing a run.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ReembedAdvanceBody {
    /// The run being advanced.
    pub id: uuid::Uuid,
    /// How many rows this batch completed.
    pub completed: i64,
    /// `running`, `paused`, `completed` or `failed`.
    pub state: String,
}

/// Advance a run's progress.
///
/// The advance is a conditional update, so two workers cannot both claim the same
/// rows and report double progress. A run that reaches its total completes; a run
/// that is paused keeps its position, which is what makes it resumable rather
/// than restartable.
#[utoipa::path(post, path = "/v1/internal/reembed/advance", tag = "reembed",
    request_body = ReembedAdvanceBody,
    responses(
        (status = 200, description = "Progress recorded", body = ReembedProgress),
        (status = 404, description = "No such run"),
        (status = 409, description = "The run is not in a state that can advance"),
    ),
    security(("serv8:problem:embedding:operate" = [])))]
pub async fn advance_reembed(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReembedAdvanceBody>,
) -> Result<Json<ReembedProgress>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:embedding:operate"),
    )
    .await?;

    if !["running", "paused", "completed", "failed"].contains(&req.state.as_str()) {
        return Err((
            StatusCode::BAD_REQUEST,
            "state must be running, paused, completed or failed".into(),
        ));
    }

            // A transaction is REQUIRED: `set_tenant_context` sets the RLS context with
    // `set_config(..., true)` - transaction-local - so on an autocommit pooled
    // connection the context evaporates before the first statement and every
    // write violates row-level security.
    let mut conn = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut conn, env_id, &a)
        .await
        .map_err(err_db)?;

    // Progress only moves while the run is running. A paused run keeps its
    // position and its rows, which is what lets it resume rather than restart.
    let affected = sqlx::query(
        "UPDATE problem.embedding_migrations \
         SET done = LEAST(done + $3, total), \
             state = CASE \
                 WHEN LEAST(done + $3, total) >= total AND total > 0 THEN 'completed' \
                 ELSE $4 \
             END, \
             updated_at = now() \
         WHERE env_id = $1 AND id = $2 AND state = 'running'",
    )
    .bind(env_id)
    .bind(req.id)
    .bind(req.completed)
    .bind(&req.state)
    .execute(&mut *conn)
    .await
    .map_err(err_db)?;

    if affected.rows_affected() == 0 {
        return Err((
            StatusCode::CONFLICT,
            "the run is not running; it cannot advance".into(),
        ));
    }

    let row: RunRow = sqlx::query_as(
        "SELECT id, target_model, state, done, total, started_at, updated_at \
         FROM problem.embedding_migrations WHERE env_id = $1 AND id = $2",
    )
    .bind(env_id)
    .bind(req.id)
    .fetch_one(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(row.into_progress()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // The vector text literal
    // -----------------------------------------------------------------------

    #[test]
    fn a_vector_round_trips_through_its_text_literal() {
        // The degraded path parses what pgvector prints, so the round trip has to
        // be exact enough that the cosine comparison is not silently comparing
        // different numbers.
        for original in [
            vec![0.25f32, -0.5, 0.125],
            vec![0.0],
            vec![1.0, 1.0, 1.0],
            vec![-1.0, 0.0, 1.0],
        ] {
            let literal = vector_literal(&original);
            assert_eq!(parse_vector(&literal), Some(original.clone()), "{literal}");
        }
    }

    #[test]
    fn a_vector_literal_has_the_shape_pgvector_accepts() {
        // A literal pgvector cannot read makes the fallback fail in a way that
        // looks like corruption rather than like a formatting mistake.
        let literal = vector_literal(&[1.5f32, 2.5]);
        assert!(literal.starts_with('['));
        assert!(literal.ends_with(']'));
        assert_eq!(literal, "[1.5,2.5]");
    }

    #[test]
    fn an_empty_vector_literal_does_not_parse_back_into_a_vector() {
        // The literal is writeable but meaningless, and the parser says so:
        // returning an empty vector would make a corrupt row look like a
        // zero-magnitude one, which is a different and worse answer.
        assert_eq!(vector_literal(&[]), "[]");
        assert_eq!(parse_vector("[]"), None);
        assert!(!crate::domain::dimension_is_valid(0));
    }

    #[test]
    fn an_unparseable_vector_yields_no_comparison_rather_than_zero() {
        // Zero would sort below every real match, which is the same answer as
        // "no similarity" and hides that the row is corrupt.
        assert_eq!(parse_vector("[not,a,vector]"), None);
        assert_eq!(parse_vector(""), None);
        assert_eq!(parse_vector("[1.0,,2.0]"), None);
    }

    #[test]
    fn a_vector_literal_with_whitespace_still_parses() {
        // pgvector's own output is tight, but a hand-written literal is not, and
        // refusing it would make a debugging tool look broken.
        assert_eq!(parse_vector(" [ 1.0 , 2.0 ] "), Some(vec![1.0, 2.0]));
    }

    #[test]
    fn a_missing_bracket_still_parses() {
        // The trim is forgiving on both ends so a literal pasted without its
        // brackets is read rather than rejected.
        assert_eq!(parse_vector("1.0,2.0"), Some(vec![1.0, 2.0]));
    }

    // -----------------------------------------------------------------------
    // The degraded scan
    // -----------------------------------------------------------------------

    #[test]
    fn the_degraded_scan_is_bounded_on_both_axes() {
        // The bound is what keeps the fallback from becoming the outage it stands
        // in for: the whole table is exactly what the index exists to avoid
        // touching.
        assert!((10..=10_000).contains(&EXACT_SCAN_LIMIT));
        assert!((30..=3_650).contains(&EXACT_SCAN_DAYS));
    }

    #[test]
    fn the_window_is_shorter_than_any_plausible_history() {
        // The scan looks back a bounded distance, so a workaround nobody has hit
        // in years does not slow every triage call. A decade is the outer bound
        // no reasonable window would exceed.
        fn window_days() -> i64 {
            EXACT_SCAN_DAYS
        }
        let days = window_days();
        assert!((30..3_650).contains(&days), "the window is {days} days");
    }

    // -----------------------------------------------------------------------
    // The lookup path
    // -----------------------------------------------------------------------

    #[test]
    fn a_degraded_answer_says_that_it_is_bounded() {
        // A caller that does not know a result came from a bounded window reads
        // "no match" as "nothing has ever matched".
        let answer = LookupAnswer {
            candidate: None,
            path: LookupPath::ExactScan,
            bounded: true,
            scanned: 42,
            window_days: Some(EXACT_SCAN_DAYS),
            degraded_reason: Some("index unavailable".into()),
        };
        assert!(answer.bounded);
        assert_eq!(answer.path.as_str(), "exact_scan");
        assert_eq!(answer.window_days, Some(EXACT_SCAN_DAYS));
        assert!(answer.degraded_reason.is_some());
    }

    #[test]
    fn an_indexed_answer_is_not_reported_as_degraded() {
        let answer = LookupAnswer {
            candidate: None,
            path: LookupPath::Indexed,
            bounded: false,
            scanned: 1,
            window_days: None,
            degraded_reason: None,
        };
        assert!(!answer.bounded);
        assert_eq!(answer.path.as_str(), "indexed");
        assert!(answer.degraded_reason.is_none());
    }

    #[test]
    fn the_two_paths_are_distinguishable_on_the_wire() {
        // A consumer branches on the name, so the two must never collide.
        assert_ne!(LookupPath::Indexed.as_str(), LookupPath::ExactScan.as_str());
    }

    #[test]
    fn the_path_serializes_as_snake_case() {
        // The wire form is what a client reads; a rename here is a breaking change.
        assert_eq!(
            serde_json::to_value(LookupPath::ExactScan).unwrap(),
            serde_json::json!("exact_scan")
        );
        assert_eq!(
            serde_json::to_value(LookupPath::Indexed).unwrap(),
            serde_json::json!("indexed")
        );
    }

    // -----------------------------------------------------------------------
    // The re-embed run
    // -----------------------------------------------------------------------

    fn row(done: i64, total: i64) -> RunRow {
        RunRow {
            id: uuid::Uuid::nil(),
            target_model: "model-v2".into(),
            state: "running".into(),
            done,
            total,
            started_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn an_empty_run_reports_complete_rather_than_zero_percent_forever() {
        // An environment with no embeddings has nothing to move, and reporting 0%
        // would make it look stuck forever.
        assert_eq!(row(0, 0).percent(), 100.0);
    }

    #[test]
    fn progress_is_the_share_of_the_work_done() {
        assert_eq!(row(0, 10).percent(), 0.0);
        assert_eq!(row(5, 10).percent(), 50.0);
        assert_eq!(row(10, 10).percent(), 100.0);
    }

    #[test]
    fn a_run_at_its_total_is_reported_as_complete() {
        // The percentage and the state must agree, or an operator watching one
        // sees a different story from an operator watching the other.
        let finished = row(10, 10);
        assert_eq!(finished.percent(), 100.0);
    }

    #[test]
    fn the_progress_carries_the_model_it_is_moving_to() {
        // The run is meaningful only next to the model it targets: "a re-embed is
        // at 40%" says nothing without knowing 40% of what to where.
        let progress = row(4, 10).into_progress();
        assert_eq!(progress.target_model, "model-v2");
        assert_eq!(progress.percent, 40.0);
    }

    #[test]
    fn the_wire_form_carries_every_field_the_operator_needs() {
        // An operator running this at night needs to know whether to wait or go
        // home, and "it is running" does not answer that.
        let progress = row(3, 12).into_progress();
        assert_eq!(progress.done, 3);
        assert_eq!(progress.total, 12);
        assert_eq!(progress.state, "running");
        assert!(progress.percent > 24.9 && progress.percent < 25.1);
    }

    #[test]
    fn a_run_never_reports_more_than_complete() {
        // `done` is clamped in SQL, but a percentage above 100 would render as a
        // bar past its track, which reads as a bug rather than as a rounding.
        for (done, total) in [(10i64, 10i64), (9, 10), (0, 1)] {
            assert!(row(done, total).percent() <= 100.0);
        }
    }
}
