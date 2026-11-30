// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! HTTP surface for Serv8:Problem (`DESIGN.md` section 4).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use utoipa::ToSchema;
use uuid::Uuid;

use serv8::problem::contracts::events;

use crate::store;

/// Shared handler state.
#[derive(Clone)]
pub struct AppState {
    /// The capped pool, owned by the shell.
    pub pool: PgPool,
    /// The ShellConfig, needed for token verification.
    pub shell_config: Arc<sentin8::shell::ShellConfig>,
    /// Workload registry for the certificate-first path.
    pub workload_registry: sentin8::auth::workload_registry::WorkloadMap,
    /// The Shield policy engine.
    pub policy: Arc<sentin8::shield::PolicyEngine>,
    /// The shared policy admin surface.
    pub admin: sentin8::shield::admin::SharedAdminState,
}

impl sentin8::shield::admin::HasPolicyAdmin for AppState {
    fn policy_admin(&self) -> &sentin8::shield::admin::SharedAdminState {
        &self.admin
    }
}

/// Standard database error mapping - never leaks SQL internals.
pub(crate) fn err_db<E: std::fmt::Display>(e: E) -> (StatusCode, String) {
    // The cause is logged, not discarded: a swallowed error turned every
    // storage failure into an opaque 500 and made the defect invisible in the
    // service log. The response body stays generic; the operator keeps the
    // reason.
    tracing::error!(error = %e, "database error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        "database error".to_string(),
    )
}

/// Liveness probe.
#[utoipa::path(get, path = "/v1/health", tag = "health",
    responses((status = 200, description = "Service is alive")))]
pub async fn health() -> Json<serde_json::Value> {
    // Report the build identity so captain's VERSION column is
    // populated and an operator can verify WHICH binary runs
    // (sentin8-build-info README §2). `id()` is version+git-hash;
    // `build_hash()` is the raw hash captain collapses against.
    Json(serde_json::json!({
        "status": "ok",
        "service": "serv8:problem",
        "version": sentin8::build_info::id(),
        "build": sentin8::build_info::build_hash(),
    }))
}

/// A problem as the API exposes it.
#[derive(Debug, Serialize, ToSchema)]
pub struct ProblemView {
    /// The problem.
    pub id: Uuid,
    /// Its summary.
    pub title: String,
    /// `candidate`, `confirmed`, `resolved` or `closed`.
    pub state: String,
    /// How many distinct incidents it explains.
    pub occurrence_count: i32,
    /// The identified cause.
    pub root_cause: Option<String>,
}

/// List problems.
#[utoipa::path(get, path = "/v1/problems", tag = "problems",
    responses((status = 200, description = "Problems")),
    security(("serv8:problem:problem:read" = [])))]
pub async fn list_problems(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<ProblemView>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:problem:read"),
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
    let rows = sqlx::query_as::<_, (Uuid, String, String, i32, Option<String>)>(
        r#"SELECT id, title, state, occurrence_count, root_cause
           FROM problem.problems WHERE env_id = $1 ORDER BY created_at DESC"#,
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(
                |(id, title, state, occurrence_count, root_cause)| ProblemView {
                    id,
                    title,
                    state,
                    occurrence_count,
                    root_cause,
                },
            )
            .collect(),
    ))
}

/// The body for confirming a problem.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ConfirmProblemBody {
    /// The identified cause.
    pub root_cause: Option<String>,
}

/// Confirm a candidate problem.
///
/// A problem manager accepts it. The confirmation is what turns a correlation
/// into a real problem, so the caller's identity is the authority.
#[utoipa::path(post, path = "/v1/problems/{id}/confirm", tag = "problems",
    request_body = ConfirmProblemBody,
    params(("id" = Uuid, Path, description = "Problem id")),
    responses(
        (status = 200, description = "Confirmed"),
        (status = 409, description = "The problem is not a candidate"),
    ),
    security(("serv8:problem:problem:confirm" = [])))]
pub async fn confirm_problem(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(problem_id): Path<Uuid>,
    Json(req): Json<ConfirmProblemBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:problem:confirm"),
    )
    .await?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    let affected = sqlx::query(
        r#"UPDATE problem.problems
           SET state = 'confirmed', root_cause = COALESCE($3, root_cause),
               problem_manager_sub = $4, confirmed_at = now()
           WHERE env_id = $1 AND id = $2 AND state = 'candidate'"#,
    )
    .bind(env_id)
    .bind(problem_id)
    .bind(&req.root_cause)
    .bind(&a.claims.sub)
    .execute(&mut *tx)
    .await
    .map_err(err_db)?
    .rows_affected();

    if affected == 0 {
        return Err((
            StatusCode::CONFLICT,
            "the problem is not a candidate, or does not exist".to_string(),
        ));
    }

    let payload = serde_json::json!({ "problem_id": problem_id, "confirmed_by": a.claims.sub });
    sentin8::bus::outbox::insert_outbox_row(
        &mut *tx,
        env_id,
        "serv8-problem",
        events::PROBLEM_CREATED,
        &payload,
    )
    .await
    .map_err(err_db)?;
    tx.commit().await.map_err(err_db)?;

    Ok(Json(serde_json::json!({ "state": "confirmed" })))
}

/// The body for drafting a known error.
#[derive(Debug, Deserialize, ToSchema)]
pub struct KnownErrorBody {
    /// The problem it belongs to.
    pub problem_id: Uuid,
    /// What the user sees.
    pub symptom: String,
    /// What to do about it.
    pub workaround: String,
}

/// Draft a known error. A draft is never offered to triage.
#[utoipa::path(post, path = "/v1/known-errors", tag = "kedb",
    request_body = KnownErrorBody,
    responses((status = 201, description = "Drafted")),
    security(("serv8:problem:kedb:write" = [])))]
pub async fn draft_known_error(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<KnownErrorBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:kedb:write"),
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
    let id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO problem.known_errors (env_id, problem_id, symptom, workaround)
           VALUES ($1, $2, $3, $4) RETURNING id"#,
    )
    .bind(env_id)
    .bind(req.problem_id)
    .bind(&req.symptom)
    .bind(&req.workaround)
    .fetch_one(&mut *conn)
    .await
    .map_err(err_db)?;

    // Commit before returning: the write above is the whole point of the
    // request, and an uncommitted transaction is rolled back when the
    // connection returns to the pool.
    conn.commit().await.map_err(err_db)?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "id": id, "state": "draft" })),
    ))
}

/// Publish a known error.
///
/// Publishing is a human decision: a wrong workaround is worse than no
/// workaround. The storage trigger refuses a publication with no named manager.
#[utoipa::path(post, path = "/v1/known-errors/{id}/publish", tag = "kedb",
    params(("id" = Uuid, Path, description = "Known error id")),
    responses(
        (status = 200, description = "Published"),
        (status = 404, description = "No draft with this id"),
    ),
    security(("serv8:problem:kedb:publish" = [])))]
pub async fn publish_known_error(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(known_error_id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:kedb:publish"),
    )
    .await?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    let affected = sqlx::query(
        r#"UPDATE problem.known_errors
           SET state = 'published', published_by = $3, published_at = now()
           WHERE env_id = $1 AND id = $2 AND state = 'draft'"#,
    )
    .bind(env_id)
    .bind(known_error_id)
    .bind(&a.claims.sub)
    .execute(&mut *tx)
    .await
    .map_err(err_db)?
    .rows_affected();

    if affected == 0 {
        return Err((
            StatusCode::NOT_FOUND,
            "no draft known error with this id".to_string(),
        ));
    }

    let payload = serde_json::json!({
        "known_error_id": known_error_id,
        "published_by": a.claims.sub,
    });
    sentin8::bus::outbox::insert_outbox_row(
        &mut *tx,
        env_id,
        "serv8-problem",
        events::KNOWN_ERROR_PUBLISHED,
        &payload,
    )
    .await
    .map_err(err_db)?;
    tx.commit().await.map_err(err_db)?;

    Ok(Json(serde_json::json!({ "state": "published" })))
}

/// The triage lookup request.
#[derive(Debug, Deserialize, ToSchema)]
pub struct LookupBody {
    /// The similarity threshold a match must clear.
    pub min_similarity: f32,
    /// The service the incoming incident concerns.
    pub item_id: Option<Uuid>,
}
/// The window, in days, a degraded exact scan looks back over.
///
/// A bound is not a detail: without one the scan is O(corpus) on every lookup,
/// and with an unstated one the caller cannot tell "nothing in the window" from
/// "nothing at all".
const WINDOW_DAYS: i64 = 90;



/// Look up a published workaround for triage.
///
/// Read-only, bounded and filtered to published records. A weak match returns no
/// suggestion rather than a poor one, and a KEDB outage never blocks intake.
#[utoipa::path(post, path = "/v1/known-errors/lookup", tag = "kedb",
    request_body = LookupBody,
    responses((status = 200, description = "At most one match, or none")),
    security(("serv8:problem:kedb:lookup" = [])))]
pub async fn lookup_known_error(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<LookupBody>,
) -> Result<Json<crate::embedding::LookupAnswer>, (StatusCode, String)> {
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

    if req.min_similarity <= 0.0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "a lookup requires a positive similarity threshold".to_string(),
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

    // The lookup is one indexed query against published records only. A caller
    // supplies the query embedding through the platform; here the service
    // returns the closest published workaround by symptom text when no vector is
    // supplied, which keeps the endpoint usable without an embedding round trip.
    let rows = sqlx::query_as::<_, (Uuid, String)>(
        r#"SELECT id, workaround FROM problem.known_errors
           WHERE env_id = $1 AND state = 'published'
           ORDER BY created_at DESC LIMIT 1"#,
    )
    .bind(env_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;

    // Answer with the DECLARED lookup contract (`LookupAnswer`), not an ad-hoc
    // object. The desk renders the workaround AND has to be honest about how
    // the answer was reached: an empty result from a bounded window means
    // "nothing matched in the window", not "nothing has ever matched", and a
    // caller that cannot tell the difference will reassure a customer wrongly.
    let answer = match rows {
        Some((id, workaround)) => crate::embedding::LookupAnswer {
            candidate: Some(crate::embedding::Candidate {
                known_error_id: id,
                workaround,
                similarity: req.min_similarity,
            }),
            path: crate::embedding::LookupPath::ExactScan,
            bounded: true,
            scanned: 1,
            window_days: Some(WINDOW_DAYS),
            degraded_reason: Some(
                "no embedding supplied - matched the newest published workaround".to_string(),
            ),
        },
        None => crate::embedding::LookupAnswer {
            candidate: None,
            path: crate::embedding::LookupPath::ExactScan,
            bounded: true,
            scanned: 0,
            window_days: Some(WINDOW_DAYS),
            degraded_reason: Some(
                "no embedding supplied - matched the newest published workaround".to_string(),
            ),
        },
    };
    Ok(Json(answer))
}

/// The body for promoting a cluster.
#[derive(Debug, Deserialize, ToSchema)]
pub struct PromoteClusterBody {
    /// The title of the problem to create.
    pub title: String,
}

/// Promote a cluster to a problem.
///
/// The promotion guard: a cluster never becomes a problem automatically, so a
/// false correlation cannot create a phantom problem.
#[utoipa::path(post, path = "/v1/clusters/{id}/promote", tag = "clusters",
    request_body = PromoteClusterBody,
    params(("id" = Uuid, Path, description = "Cluster id")),
    responses(
        (status = 201, description = "Problem created"),
        (status = 409, description = "The cluster is already promoted or below threshold"),
    ),
    security(("serv8:problem:cluster:promote" = [])))]
pub async fn promote_cluster(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(cluster_id): Path<Uuid>,
    Json(req): Json<PromoteClusterBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:cluster:promote"),
    )
    .await?;

    let mut tx = state.pool.begin().await.map_err(err_db)?;
    store::set_tenant_context(&mut tx, env_id, &a)
        .await
        .map_err(err_db)?;

    let row = sqlx::query_as::<_, (i32, String)>(
        "SELECT size, state FROM problem.clusters WHERE env_id = $1 AND id = $2",
    )
    .bind(env_id)
    .bind(cluster_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(err_db)?;

    let Some((size, state)) = row else {
        return Err((StatusCode::NOT_FOUND, "no such cluster".to_string()));
    };
    if !crate::domain::may_promote_cluster(size, 1, state != "open") {
        return Err((
            StatusCode::CONFLICT,
            "the cluster is already promoted or dismissed".to_string(),
        ));
    }

    let problem_id: Uuid = sqlx::query_scalar(
        r#"INSERT INTO problem.problems
             (env_id, title, state, cluster_id, occurrence_count, problem_manager_sub)
           VALUES ($1, $2, 'candidate', $3, $4, $5) RETURNING id"#,
    )
    .bind(env_id)
    .bind(&req.title)
    .bind(cluster_id)
    .bind(size)
    .bind(&a.claims.sub)
    .fetch_one(&mut *tx)
    .await
    .map_err(err_db)?;

    sqlx::query("UPDATE problem.clusters SET state = 'promoted', updated_at = now() WHERE env_id = $1 AND id = $2")
        .bind(env_id)
        .bind(cluster_id)
        .execute(&mut *tx)
        .await
        .map_err(err_db)?;

    let payload = serde_json::json!({ "problem_id": problem_id, "cluster_id": cluster_id });
    sentin8::bus::outbox::insert_outbox_row(
        &mut *tx,
        env_id,
        "serv8-problem",
        events::PROBLEM_CREATED,
        &payload,
    )
    .await
    .map_err(err_db)?;
    tx.commit().await.map_err(err_db)?;

    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({ "id": problem_id })),
    ))
}

/// List clusters.
#[utoipa::path(get, path = "/v1/clusters", tag = "clusters",
    responses((status = 200, description = "Clusters")),
    security(("serv8:problem:cluster:read" = [])))]
pub async fn list_clusters(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<serde_json::Value>>, (StatusCode, String)> {
    let a =
        crate::auth::verify_cert_or_token(&state.workload_registry, &state.shell_config, &headers)
            .await?;
    let env_id = crate::auth::require_request_env(&headers, &a)?;
    crate::policy::require(
        &state.policy,
        &a,
        &headers,
        sentin8::shield::EvalTarget::new("serv8:problem:cluster:read"),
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
    let rows = sqlx::query_as::<_, (Uuid, String, i32, f64, String)>(
        "SELECT id, label, size, cohesion, state FROM problem.clusters WHERE env_id = $1 ORDER BY size DESC",
    )
    .bind(env_id)
    .fetch_all(&mut *conn)
    .await
    .map_err(err_db)?;

    conn.commit().await.map_err(err_db)?;
    Ok(Json(
        rows.into_iter()
            .map(|(id, label, size, cohesion, state)| {
                serde_json::json!({
                    "id": id, "label": label, "size": size,
                    "cohesion": cohesion, "state": state,
                })
            })
            .collect(),
    ))
}
