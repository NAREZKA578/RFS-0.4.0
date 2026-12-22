//! The server's test suite, one module per concern (the modules keep their
//! original names and contents from the single-file layout).
//!
//! Every module sees the same prelude: the parent `server` namespace plus
//! every submodule's `pub(super)` helpers, so a test can name the exact gate,
//! table or rule it exercises.

use super::auth::*;
use super::config::*;
use super::events::*;
use super::gate::*;
use super::layers::*;
use super::outbox::*;
use super::session::*;
use super::snapshots::*;
use super::tables::*;
use super::wire::*;
use super::*;
use crate::bandwidth::BandwidthStats;
use crate::connection::{ConnectionConfig, ConnectionState};
use crate::limits::*;
use crate::snapshot::{Snapshot, LAYER_RESYNC_TICKS};
use rfs_core::entity::{PlayerEntity, ShipEntity};
use rfs_core::packet::*;
use rfs_core::spatial::InterestConfig;
use rfs_core::time::FIXED_DT;
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

mod address_reconnect_tests;
mod ban_live_disconnect_tests;
mod bounded_queue_tests;
mod buffer_expansion_tests;
mod event_interest_tests;
mod event_lane_separation_tests;
mod first_full_admission_tests;
mod first_full_queue_tests;
mod intro_timeout_tests;
mod layer_confirm_tests;
mod outbox_overflow_recovery_tests;
mod resync_request_tests;
mod stage_one_sequence_tests;
mod stage_one_transport_gate_tests;
mod stage_two_command_tests;
