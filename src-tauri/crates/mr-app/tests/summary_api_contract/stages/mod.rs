use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::support::{http, open_sse, read_sse_until_terminal, Contract, CANARY};

mod artifact_states;
mod catalog_and_errors;
mod classifier_modes;
mod concurrency;
mod errors_and_routes;
mod first_generate;
mod fixture;
mod generation_modes;
mod rename_and_stale;
mod schema_versions;
mod sse_cancel;
mod stale_and_headless;
mod system_and_recording;
mod templates;

pub(crate) use artifact_states::artifact_states;
pub(crate) use catalog_and_errors::catalog_and_errors;
pub(crate) use classifier_modes::classifier_modes;
pub(crate) use concurrency::concurrency;
pub(crate) use errors_and_routes::errors_and_routes;
pub(crate) use first_generate::first_generate;
pub(crate) use fixture::fixture;
pub(crate) use generation_modes::generation_modes;
pub(crate) use rename_and_stale::rename_and_stale;
pub(crate) use schema_versions::schema_versions;
pub(crate) use sse_cancel::sse_cancel;
pub(crate) use stale_and_headless::stale_and_headless;
pub(crate) use system_and_recording::system_and_recording;
pub(crate) use templates::templates;
