//! Rendering: the Spanish for a message, kept beside it and never in the chat itself. This part
//! is built after the learner; until then each hook does nothing.

pub mod types;

use helm_ipc::{EventSink, OpRegistry, Services};
use std::sync::Arc;

pub fn register_ops(_reg: &mut OpRegistry) {}

pub fn register_migrations(_reg: &mut helm_core::db::MigrationRegistry) {}

pub fn register_services(_services: &mut Services, _events: &Arc<dyn EventSink>) {}
