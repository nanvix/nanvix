// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Addresses of the interfaces of the local host, which are listed again only when the host
//! notifies a change of them.

//==================================================================================================
// Imports
//==================================================================================================

use ::std::{
    net::IpAddr,
    sync::{
        LazyLock,
        Mutex,
        PoisonError,
    },
};

//==================================================================================================
// AddressCache
//==================================================================================================

/// Takes the changes of the addresses of the host that it notified since the last call, and
/// returns whether there was one.
type HostChanges = Box<dyn FnMut() -> bool + Send>;

///
/// # Description
///
/// Last listing of the IPv4 and IPv6 addresses of the interfaces of the local host, which a lookup
/// lists again only after the host notifies a change of them or after a failed listing, or each
/// time if the host cannot notify changes.
///
pub(super) struct AddressCache<C> {
    /// Takes the changes that the host notified (see [`HostChanges`]), or `None` if it cannot.
    changes: Option<C>,
    /// Last listing, unless the host notified a change since it was taken.
    listing: Option<Vec<IpAddr>>,
}

impl<C: FnMut() -> bool> AddressCache<C> {
    /// Creates a cache that takes the changes of the addresses from `changes`, or that lists them
    /// for each lookup if it is `None`.
    pub(super) fn new(changes: Option<C>) -> Self {
        Self {
            changes,
            listing: None,
        }
    }

    /// Returns the addresses, which `list` lists unless the cache holds a listing that no change
    /// followed, or the error of `list`.
    pub(super) fn lookup(
        &mut self,
        list: impl FnOnce() -> Result<Vec<IpAddr>, i32>,
    ) -> Result<Vec<IpAddr>, i32> {
        // The changes are taken before listing, so that one during the listing makes the next
        // lookup list again.
        if self.changes.as_mut().is_none_or(|take| take()) {
            self.listing = None;
        }
        if let Some(listing) = &self.listing {
            return Ok(listing.clone());
        }
        let listing: Vec<IpAddr> = list()?;
        if self.changes.is_some() {
            self.listing = Some(listing.clone());
        }
        Ok(listing)
    }
}

/// Addresses of the interfaces of the local host (see [`lookup`]).
static ADDRESSES: LazyLock<Mutex<AddressCache<HostChanges>>> = LazyLock::new(|| {
    let changes: Option<HostChanges> = match crate::platform::AddressWatch::new() {
        Ok(mut watch) => Some(Box::new(move || watch.take())),
        Err(error) => {
            ::log::warn!(
                "lookup(): cannot watch the addresses of the host, which are listed for each \
                 check of a rule for the local host (error={error})"
            );
            None
        },
    };
    Mutex::new(AddressCache::new(changes))
});

/// Returns the IPv4 and IPv6 addresses of the interfaces of the local host, or the error of listing
/// them.
pub(super) fn lookup() -> Result<Vec<IpAddr>, i32> {
    // Each step of a lookup leaves the cache consistent, so one that panicked does not spoil it.
    ADDRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .lookup(crate::platform::interface_addresses)
}

//==================================================================================================
// Unit tests
//==================================================================================================

#[cfg(test)]
mod tests;
