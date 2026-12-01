// SPDX-FileCopyrightText: 2026 Fernando Sanjar Mazzilli
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end scenarios (binary `e2e`). See the crate README for the list and what they do not
//! cover. Test names are `<module>::<scenario>`; the plan's `e2e::<scenario>` names are the
//! scenario part.
#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    missing_docs
)]

mod batch;
mod canary;
mod cli;
mod harness;
mod m6;
mod misc;
mod poll_tls;
#[allow(dead_code)]
mod pty;
mod resolve;
mod security;
mod steps;
