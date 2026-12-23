//! Platform-independent memory monitoring data and analysis.
#![forbid(unsafe_code)]

pub mod apps;
pub mod breakdown;
pub mod budget;
pub mod config;
pub mod diagnostics;
pub mod entry;
pub mod growth;
pub mod incident_report;
pub mod incidents;
pub mod killers;
pub mod limit;
pub mod local_time;
pub mod metrics;
pub mod prediction;
pub mod pressure;
pub mod recovery;
pub mod rules;
pub mod snapshot;
