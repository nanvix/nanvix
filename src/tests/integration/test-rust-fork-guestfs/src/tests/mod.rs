// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use crate::Module;

//==================================================================================================
// Modules
//==================================================================================================

mod fork_fds;

//==================================================================================================
// Constants
//==================================================================================================

/// The file-descriptor duplication test modules, in the order in which they run.
pub const MODULES: &[Module] = &[("fork_fds", fork_fds::run)];
