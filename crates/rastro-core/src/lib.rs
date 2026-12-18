//! Core of rastro: the `$exception` event model, the ECMA-426 source map decoder and its
//! conformance runner and, in later sprints, symbolication, grouping and spike detection.

pub mod conformance;
pub mod event;
pub mod sourcemap;
