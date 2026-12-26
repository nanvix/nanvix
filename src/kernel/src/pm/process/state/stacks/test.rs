// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::ThreadStacks;
use crate::hal::mem::VirtualAddress;
use ::arch::mem::PAGE_SIZE;
use ::sys::pm::ThreadIdentifier;

//==================================================================================================
// Constants
//==================================================================================================

/// Lowest address of the stack of the thread that duplicates the process.
const STACK_BASE: usize = 0x6800_0000;

/// Size of the stacks of the threads of the process.
const STACK_SIZE: usize = 32 * PAGE_SIZE;

/// Lowest address of the stack that the thread of each child starts on.
const FORK_STACK_BASE: usize = 0x4010_0010;

/// Size of the stack that the thread of each child starts on.
const FORK_STACK_SIZE: usize = PAGE_SIZE;

//==================================================================================================
// Tests
//==================================================================================================

/// Verifies that a child gets the stack that its thread starts on and the stack of the thread that
/// duplicated the process, but not the stack of another thread.
fn test_duplicate_keeps_the_calling_thread() -> bool {
    let caller: ThreadIdentifier = ThreadIdentifier::from(2);
    let other: ThreadIdentifier = ThreadIdentifier::from(3);
    let other_base: usize = STACK_BASE + 2 * STACK_SIZE;
    let mut stacks: ThreadStacks = ThreadStacks::new();
    for (tid, base) in [(caller, STACK_BASE), (other, other_base)] {
        if let Err(error) = stacks.try_reserve() {
            error!("failed to make room for a stack (error={error:?})");
            return false;
        }
        stacks.insert(tid, VirtualAddress::new(base), STACK_SIZE);
    }

    let child: ThreadStacks = match stacks.try_duplicate(
        caller,
        ThreadIdentifier::from(4),
        VirtualAddress::new(FORK_STACK_BASE),
        FORK_STACK_SIZE,
    ) {
        Ok(child) => child,
        Err(error) => {
            error!("failed to duplicate the stacks (error={error:?})");
            return false;
        },
    };
    if !child.contains(FORK_STACK_BASE)
        || !child.contains(STACK_BASE + STACK_SIZE - 1)
        || child.contains(other_base)
    {
        error!("the child does not get the stacks of the calling thread only");
        return false;
    }

    true
}

/// Verifies that successive generations of children, whose threads all start on the same stack,
/// record that stack once.
fn test_duplicate_records_a_range_once() -> bool {
    let mut stacks: ThreadStacks = ThreadStacks::new();
    let mut tid: ThreadIdentifier = ThreadIdentifier::from(2);
    for generation in 3..8 {
        let child_tid: ThreadIdentifier = ThreadIdentifier::from(generation);
        stacks = match stacks.try_duplicate(
            tid,
            child_tid,
            VirtualAddress::new(FORK_STACK_BASE),
            FORK_STACK_SIZE,
        ) {
            Ok(child) => child,
            Err(error) => {
                error!("failed to duplicate the stacks (generation={generation}, error={error:?})");
                return false;
            },
        };
        tid = child_tid;
    }

    if stacks.ranges.len() != 1 {
        error!(
            "the stack of the children is recorded more than once (ranges={})",
            stacks.ranges.len()
        );
        return false;
    }

    true
}

//==================================================================================================
// Public Standalone Functions
//==================================================================================================

/// Runs the in-kernel tests of the stacks of the threads of a process.
pub fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_duplicate_keeps_the_calling_thread);
    passed &= run_test!(test_duplicate_records_a_range_once);
    passed
}
