// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::FrameAddress,
    mm::phys::frame,
};
use ::arch::mem;
use ::core::mem::ManuallyDrop;
use ::sys::error::{
    Error,
    ErrorCode,
};

//==================================================================================================
// User Frame
//==================================================================================================

///
/// # Description
///
/// A type that represents a user frame.
///
#[derive(Debug)]
pub struct UserFrame {
    /// Frame address.
    addr: FrameAddress,
}

impl UserFrame {
    ///
    /// # Description
    ///
    /// Instantiates a user frame.
    ///
    /// # Parameters
    ///
    /// - `addr`: Frame address.
    ///
    /// # Returns
    ///
    /// A user frame.
    ///
    pub fn new(addr: FrameAddress) -> Self {
        Self { addr }
    }

    ///
    /// # Description
    ///
    /// Returns the physical address of the target user frame.
    ///
    /// # Returns
    ///
    /// The physical address of the target user frame.
    ///
    pub fn address(&self) -> FrameAddress {
        self.addr
    }

    ///
    /// # Description
    ///
    /// Consumes the user frame without freeing the underlying physical frame.
    ///
    /// # Returns
    ///
    /// The frame address.
    ///
    pub fn leak(self) -> FrameAddress {
        let this: ManuallyDrop<Self> = ManuallyDrop::new(self);
        this.addr
    }

    ///
    /// # Description
    ///
    /// Adds a new reference to the underlying physical frame and returns a fresh
    /// [`UserFrame`] handle that owns that reference. The two handles share the
    /// same physical frame, and the frame is only reclaimed once both handles are
    /// dropped.
    ///
    /// This is the building block for copy-on-write sharing: the parent retains
    /// its handle, the child receives the returned handle.
    ///
    /// # Returns
    ///
    /// On success, a new [`UserFrame`] that aliases the same physical frame as
    /// `self`. On failure, an error is returned.
    ///
    pub fn share(&self) -> Result<UserFrame, Error> {
        frame::share(self.addr)?;
        Ok(Self { addr: self.addr })
    }

    ///
    /// # Description
    ///
    /// Returns the current reference count of the underlying physical frame.
    ///
    /// # Returns
    ///
    /// Upon success, the current reference count of the underlying physical frame is returned.
    /// Upon failure, an error is returned instead.
    ///
    pub fn refcount(&self) -> Result<u8, Error> {
        frame::refcount(self.addr)
    }
}

impl Drop for UserFrame {
    fn drop(&mut self) {
        if let Err(e) = frame::free(self.addr) {
            error!("failed to free user frame: {:?}", e);
        }
    }
}

//==================================================================================================
// User Frame Range
//==================================================================================================

///
/// # Description
///
/// A type that represents a run of physically contiguous user frames. Dropping the run frees every
/// frame that it owns.
///
#[derive(Debug)]
pub struct UserFrameRange {
    /// Address of the first frame.
    base: FrameAddress,
    /// Number of frames.
    count: usize,
}

impl UserFrameRange {
    /// Returns the number of frames in the target run.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Returns the address of the `index`-th frame of the target run, or `None` if the run has no
    /// such frame.
    pub fn frame(&self, index: usize) -> Option<FrameAddress> {
        if index >= self.count {
            return None;
        }
        FrameAddress::from_raw_value(self.base.into_raw_value() + index * mem::FRAME_SIZE).ok()
    }

    /// Clears every frame of the target run with a single fill.
    pub fn clear(&mut self) -> Result<(), Error> {
        let base: *mut u8 = self.base.into_raw_value() as *mut u8;
        crate::mm::virt::memset(base, 0, self.count * mem::FRAME_SIZE)
            .inspect_err(|e| error!("memset failed: {e:?}"))
    }

    /// Removes `count` frames from the front of the target run without freeing them. The caller
    /// takes over the ownership of these frames, as with [`UserFrame::leak`].
    pub fn leak_front(&mut self, count: usize) {
        // The run is left empty if no frame follows the removed ones.
        self.base = self.frame(count).unwrap_or(self.base);
        self.count = self.count.saturating_sub(count);
    }

    /// Appends `frame` to the target run, taking over its ownership, if it directly follows the last
    /// frame of the run. Otherwise, `frame` is handed back.
    pub fn try_push(&mut self, frame: UserFrame) -> Result<(), UserFrame> {
        let next: usize = self.base.into_raw_value() + self.count * mem::FRAME_SIZE;
        if frame.address().into_raw_value() != next {
            return Err(frame);
        }
        frame.leak();
        self.count += 1;
        Ok(())
    }
}

impl From<UserFrame> for UserFrameRange {
    fn from(frame: UserFrame) -> Self {
        Self {
            base: frame.leak(),
            count: 1,
        }
    }
}

impl Drop for UserFrameRange {
    fn drop(&mut self) {
        for index in 0..self.count {
            if let Some(Err(e)) = self.frame(index).map(frame::free) {
                error!("failed to free user frame: {:?}", e);
            }
        }
    }
}

//==================================================================================================
// User Frame Pool
//==================================================================================================

///
/// # Description
///
/// Thin facade over the module-level [`frame`](super::frame) allocator. Exists as a distinct type
/// so user-frame allocation has its own entry point ([`Upool::alloc`] returning [`UserFrame`]).
///
#[derive(Debug)]
pub struct Upool {
    /// Number of contiguous allocations that fell back to single frames, warned at powers of two.
    fallbacks: usize,
}

impl Upool {
    ///
    /// # Description
    ///
    /// Instantiates a user frame pool.
    ///
    /// # Returns
    ///
    /// A user frame pool.
    ///
    pub(super) fn new() -> Self {
        Self { fallbacks: 0 }
    }

    ///
    /// # Description
    ///
    /// Allocates a single user frame from the user frame pool.
    ///
    /// # Returns
    ///
    /// Upon success, a user frame is returned. Upon failure, an error is returned instead.
    ///
    pub fn alloc(&mut self) -> Result<UserFrame, Error> {
        let addr: FrameAddress = frame::alloc()?;
        Ok(UserFrame::new(addr))
    }

    ///
    /// # Description
    ///
    /// Allocates a run of `count` physically contiguous user frames from the user frame pool. The run
    /// starts at the frame that [`Self::alloc`] would allocate, the lowest free frame past the
    /// allocation hint, and the rest of it is allocated with a single scan of the frame bitmap.
    ///
    /// # Returns
    ///
    /// Upon success, `Ok(Some(frames))` is returned, and upon failure, an error. If the frames that
    /// follow the first one are not free, `Ok(None)` is returned, with a warning, and no frame is
    /// kept: the caller should reuse free frames one by one, as fresh ones are slow to first touch.
    ///
    pub fn alloc_contiguous(&mut self, count: usize) -> Result<Option<UserFrameRange>, Error> {
        let mut run: UserFrameRange = UserFrameRange::from(self.alloc()?);
        if count > 1 {
            let next: usize = run.base.into_raw_value() + mem::FRAME_SIZE;
            match frame::alloc_contiguous(count - 1) {
                Ok(base) if base.into_raw_value() == next => run.count = count,
                // Free the rest before the first frame, which moves the allocation hint back to it.
                Ok(base) => drop(UserFrameRange {
                    base,
                    count: count - 1,
                }),
                Err(error) if error.code == ErrorCode::OutOfMemory => {},
                Err(error) => return Err(error),
            }
            if run.count != count {
                self.fallbacks = self.fallbacks.wrapping_add(1);
                if self.fallbacks.is_power_of_two() {
                    warn!("memory is fragmented (count={count}, fallbacks={})", self.fallbacks);
                }
                return Ok(None);
            }
        }
        Ok(Some(run))
    }
}
