// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Structures
//==================================================================================================

/// Address of the guard word of an active request.
///
/// The word counts the responses that the thread of the request set aside for it. A guarded receive
/// waits for a message only while the word is zero, so a thread that waits for a response never
/// blocks while it holds that response already, even if a signal handler set the response aside
/// after the thread checked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestGuard(usize);

//==================================================================================================
// Implementations
//==================================================================================================

impl RequestGuard {
    /// Creates the guard whose word is `word`.
    pub(super) fn new(word: &u32) -> Self {
        Self(word as *const u32 as usize)
    }

    /// Returns the address of the guard word.
    pub const fn address(self) -> usize {
        self.0
    }
}
