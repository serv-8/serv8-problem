// SPDX-FileCopyrightText: Copyright Logically Magic Inc. <hello@logicallymagic.com>
// SPDX-FileCopyrightText: Copyright Hamid Jahanzad <Hamid@Jahanzad.com>
// SPDX-FileCopyrightText: Copyright Contributors to the Serv8:Problem
// SPDX-License-Identifier: Apache-2.0

//! Sentin8 Serv8:Problem.
//!
//! Recurring incidents and the workarounds that end them. A cluster is a
//! working set, a problem is a decision about one, and a known error is
//! a published workaround - three distinct things (`DESIGN.md` section 2).

#![deny(missing_docs)]

/// Request authentication - certificate first, bearer fallback.
/// The admin UI page definitions.
pub mod admin;
/// Request authentication.
pub mod auth;
/// Pure domain logic.
pub mod domain;
/// The degraded lookup path and the re-embed operator run.
pub mod embedding;
/// HTTP handlers.
pub mod handlers;
/// OpenAPI spec assembly.
pub mod openapi;
/// The Shield authorization bridge.
pub mod policy;
/// Service self-registration declarations.
pub mod registration;
/// Axum router and state construction.
pub mod server;
/// Storage: the SQL behind each handler.
/// Operational visibility.
pub mod status;
/// Storage: the SQL behind each handler.
pub mod store;
