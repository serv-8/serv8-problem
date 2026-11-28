// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! OpenAPI document for Serv8:Problem.

use utoipa::OpenApi;

/// The assembled OpenAPI document.
#[derive(OpenApi)]
#[openapi(
    info(
        title = "Serv8:Problem",
        description = "Recurrence clustering over closed incidents, problems that only exist through a recorded promotion decision, and a known error database whose published workarounds triage may apply.",
        license(name = "Apache-2.0")
    ),
    paths(
        crate::handlers::health,
        crate::status::operational_status,
        crate::admin::render_page,
        crate::handlers::list_problems,
        crate::handlers::confirm_problem,
        crate::handlers::draft_known_error,
        crate::handlers::publish_known_error,
        crate::handlers::lookup_known_error,
        crate::embedding::match_known_error,
        crate::embedding::start_reembed,
        crate::embedding::reembed_progress,
        crate::embedding::advance_reembed,
        crate::handlers::list_clusters,
        crate::handlers::promote_cluster,
    ),
    components(schemas(
        crate::status::OperationalStatus,
        crate::embedding::LookupRequest,
        crate::embedding::LookupAnswer,
        crate::embedding::Candidate,
        crate::embedding::LookupPath,
        crate::embedding::ReembedStartBody,
        crate::embedding::ReembedProgress,
        crate::embedding::ReembedAdvanceBody,
        crate::handlers::ProblemView,
        crate::handlers::ConfirmProblemBody,
        crate::handlers::KnownErrorBody,
        crate::handlers::LookupBody,
        crate::handlers::PromoteClusterBody,
    )),
    tags(
        (name = "health", description = "Liveness"),
        (name = "status", description = "Operational lags"),
        (name = "problems", description = "Problems"),
        (name = "reembed", description = "The explicit embedding-model migration"),
        (name = "kedb", description = "The known error database"),
        (name = "clusters", description = "Recurrence clusters"),
    )
)]
pub struct ProblemOpenApi;

/// Serialize the OpenAPI document for the registration dump.
///
/// Returns `Value::Null` rather than panicking: this runs inside the CLI's
/// `--print-registration` path, where a panic would surface as an opaque
/// process crash instead of a diagnosable error.
pub fn dump() -> serde_json::Value {
    use utoipa::OpenApi as _;
    serde_json::to_value(ProblemOpenApi::openapi()).unwrap_or(serde_json::Value::Null)
}
