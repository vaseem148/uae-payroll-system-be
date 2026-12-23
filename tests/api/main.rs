//! The API against a real PostgreSQL. Each test gets its own copy of the demo database.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod audit;
mod changes;
mod contract;
mod demo;
mod documents;
mod jobs;
mod leave;
mod lessons;
mod people;
mod privacy;
mod refused;
mod reports;
mod runs;
mod session;
mod support;
mod wps;
