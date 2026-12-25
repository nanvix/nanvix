// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use crate::Module;

//==================================================================================================
// Modules
//==================================================================================================

mod bulk_unaligned;
mod fork;
mod peer_exit;

//==================================================================================================
// Constants
//==================================================================================================

/// The `fork()` test modules, in the order in which they run.
pub const MODULES: &[Module] = &[
    ("fork", fork::run),
    ("bulk_unaligned", bulk_unaligned::run),
    ("peer_exit", peer_exit::run),
];
