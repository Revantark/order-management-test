// Tests may panic (unwrap/assert); production code paths stay strict.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod api;
pub mod application;
pub mod domain;
pub mod infrastructure;
