// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use crate::Module;

//==================================================================================================
// Modules
//==================================================================================================

mod fork_hostfs;

//==================================================================================================
// Constants
//==================================================================================================

/// The host-filesystem file-descriptor duplication test modules, in the order in which they run.
pub const MODULES: &[Module] = &[("fork_hostfs", fork_hostfs::run)];
