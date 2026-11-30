// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! Service self-registration data for Serv8:Problem.
//!
//! Output via `--print-registration`. `sentin8-cli vertical enroll` provisions
//! the platform and vertical rows from it.
//!
//! See `registry.md` and `DESIGN.md` section 4.

use sentin8::registration::{
    AdminScope, EventTriggerDecl, M2mGrant, PgRole, PolicySetDecl, Registration, SqlMigration,
};

/// The pages Sentin8:Dash renders for this service.
///
/// Declared rather than discovered: Dash builds its sidebar from this list,
/// so a page that is not here is unreachable no matter what the renderer knows
/// about. The icons are Material Icons code points.
const ADMIN_PAGES: &[sentin8::registration::AdminUiPage] = &[
    sentin8::registration::AdminUiPage {
        route: "problems",
        label: "Problems",
        ui_endpoint: "/v1/admin/ui/problems",
        data_endpoint: "/v1/admin/problems",
        icon: "0xe88a",
    },
    sentin8::registration::AdminUiPage {
        route: "known-errors",
        label: "Known errors",
        ui_endpoint: "/v1/admin/ui/known-errors",
        data_endpoint: "/v1/admin/known-errors",
        icon: "0xe88a",
    },
    sentin8::registration::AdminUiPage {
        route: "clusters",
        label: "Clusters",
        ui_endpoint: "/v1/admin/ui/clusters",
        data_endpoint: "/v1/admin/clusters",
        icon: "0xe88a",
    },
];

const SQL_1_INIT: &str = include_str!("../sql/init.sql");

const PG_ROLES: &[PgRole] = &[PgRole {
    scope: "serv8:problem:read,serv8:problem:write",
    role: "serv8_problem_service",
    bypass_rls: false,
    database: "serv8",
    cross_schema_grants: &[],
}];

const ADMIN_SCOPES: &[AdminScope] = &[
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:problem:read"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:problem:write"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:problem:confirm"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:problem:resolve"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:kedb:read"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:kedb:write"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:kedb:publish"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:cluster:read"),
    AdminScope::Tuple("serv8:problem:admin", "serv8:problem:cluster:promote"),
    AdminScope::Tuple("serv8:problem:service", "serv8:problem:kedb:lookup"),
];

const M2M_GRANTS: &[M2mGrant] = &[
    M2mGrant {
        workload: "serv8:problem",
        scopes: &["sentin8:bus:produce", "sentin8:bus:consume"],
    },
    M2mGrant {
        workload: "problem",
        scopes: &["sentin8:bus:produce", "sentin8:bus:consume"],
    },
    M2mGrant {
        workload: "serv8:problem-policy",
        scopes: &["sentin8:bus:consume", "sentin8:stat:measure"],
    },
    M2mGrant {
        workload: "problem-policy",
        scopes: &["sentin8:bus:consume", "sentin8:stat:measure"],
    },
    M2mGrant {
        workload: "problem-audit",
        scopes: &["sentin8:sys:audit:write"],
    },
    // The database-free HostContextResolver's resolve workload: on a
    // cache miss it calls Sys `GET /v1/resolve/hostname` with this
    // certificate identity (sentin8-tls context.rs `resolve_transport`).
    // Without it the resolve 401s and every tenant hostname answers 421
    // (Misdirected Request) - the app shows "Could not load".
    M2mGrant {
        workload: "serv8-problem-tls",
        scopes: &["sentin8:sys:instances:read"],
    },

];

const POLICIES: &[PolicySetDecl] = &[PolicySetDecl {
    policy_set_name: "serv8-problem-authorization",
    description: "Read in the environment; write behind the administrative scope.",
    policies: r#"
permit(
    principal,
    action == Action::"serv8:problem:problem:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:problem:problem:read")
        || principal.scopes.contains("serv8:problem:admin"))
};

permit(
    principal,
    action == Action::"serv8:problem:problem:write",
    resource
) when {
    principal.scopes.contains("serv8:problem:problem:write")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:problem:confirm",
    resource
) when {
    principal.scopes.contains("serv8:problem:problem:confirm")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:problem:resolve",
    resource
) when {
    principal.scopes.contains("serv8:problem:problem:resolve")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:kedb:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:problem:kedb:read")
        || principal.scopes.contains("serv8:problem:admin"))
};

permit(
    principal,
    action == Action::"serv8:problem:kedb:write",
    resource
) when {
    principal.scopes.contains("serv8:problem:kedb:write")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:kedb:publish",
    resource
) when {
    principal.scopes.contains("serv8:problem:kedb:publish")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:cluster:read",
    resource
) when {
    principal.env_id != ""
    && (principal.scopes.contains("serv8:problem:cluster:read")
        || principal.scopes.contains("serv8:problem:admin"))
};

permit(
    principal,
    action == Action::"serv8:problem:cluster:promote",
    resource
) when {
    principal.scopes.contains("serv8:problem:cluster:promote")
    || principal.scopes.contains("serv8:problem:admin")
};

permit(
    principal,
    action == Action::"serv8:problem:kedb:lookup",
    resource
) when {
    principal.scopes.contains("serv8:problem:kedb:lookup")
};
"#,
    schema: Some(
        r#"entity User { scopes: Set<String>, env_id: String };
entity Resource;
action "serv8:problem:cluster:promote" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:cluster:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:kedb:lookup" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:kedb:publish" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:kedb:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:kedb:write" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:problem:confirm" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:problem:read" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:problem:resolve" appliesTo { principal: [User], resource: [Resource] };
action "serv8:problem:problem:write" appliesTo { principal: [User], resource: [Resource] };"#,
    ),
    mode: "enforced",
    default_enabled: true,
}];

/// The events this service consumes.
///
/// A reaction this service owns is a direct consumer of the stream, not a
/// function: the vertical routes work to the service that owns it.
fn event_triggers() -> &'static [EventTriggerDecl] {
    use std::sync::OnceLock;
    static TRIGGERS: OnceLock<&'static [EventTriggerDecl]> = OnceLock::new();
    TRIGGERS.get_or_init(|| {
        let decls = vec![
            EventTriggerDecl {
                event_type: "serv8:ticket:incident:closed",
                target: serde_json::json!({ "kind": "direct" }),
                consumer_group: "serv8-problem-cluster",
                retry: serde_json::json!({ "max_retries": 5, "backoff": "exponential" }),
            },
            EventTriggerDecl {
                event_type: "serv8:ticket:incident:major_declared",
                target: serde_json::json!({ "kind": "direct" }),
                consumer_group: "serv8-problem-cluster",
                retry: serde_json::json!({ "max_retries": 5, "backoff": "exponential" }),
            },
        ];
        Box::leak(decls.into_boxed_slice())
    })
}

/// Print the registration JSON for the CLI.
///
/// # Errors
///
/// Propagates a serialization failure rather than emitting a partial document.
pub fn print(section: Option<String>) -> anyhow::Result<()> {
    let reg = Registration {
        service_type: "serv8:problem",
        subdomain: "problem",
        health_path: "/v1/health",
        exposure: "internal",
        admin_scopes: ADMIN_SCOPES,
        error_codes: &[],
        consent_providers: &[],
        consent_flows: &[],
        admin_ui: Some(sentin8::registration::AdminUi {
            label: "Serv8 Problem",
            icon: "0xe88a",
            service_flag: "serv8_problem",
            pages: ADMIN_PAGES,
        }),
        sql_migrations: vec![SqlMigration {
            version: 1,
            name: "init",
            sql: SQL_1_INIT,
        }],
        pg_roles: PG_ROLES,
        policies: POLICIES,
        relations: &[],
        event_triggers: event_triggers(),
        schedules: &[],
        audit_findings: None,
        service_actions: None,
        m2m_grants: Some(M2M_GRANTS),
        openapi_url: "/openapi.json",
        openapi: crate::openapi::dump,
    };
    sentin8::registration::print_registration(section, &reg, crate::openapi::dump)
}
