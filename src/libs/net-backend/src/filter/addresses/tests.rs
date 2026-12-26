// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::*;
use ::std::{
    cell::{
        Cell,
        RefCell,
    },
    net::Ipv4Addr,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Addresses that the fake listing returns until they change.
const BEFORE: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
    IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
];

/// Addresses that the fake listing returns after they change.
const AFTER: [IpAddr; 2] = [
    IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)),
    IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)),
];

/// Error of a failed fake listing.
const LISTING_ERROR: i32 = 105;

//==================================================================================================
// Unit Tests
//==================================================================================================

#[test]
fn addresses_are_listed_again_only_after_a_change() {
    let changed: Cell<bool> = Cell::new(false);
    let mut cache = AddressCache::new(Some(|| changed.replace(false)));
    let addresses: RefCell<Vec<IpAddr>> = RefCell::new(BEFORE.to_vec());
    let listings: Cell<usize> = Cell::new(0);
    let list = || {
        listings.set(listings.get() + 1);
        Ok(addresses.borrow().clone())
    };
    assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    assert_eq!(listings.get(), 1);
    // A change that the host notifies makes the next lookup list again.
    *addresses.borrow_mut() = AFTER.to_vec();
    changed.set(true);
    assert_eq!(cache.lookup(list), Ok(AFTER.to_vec()));
    assert_eq!(cache.lookup(list), Ok(AFTER.to_vec()));
    assert_eq!(listings.get(), 2);
}

#[test]
fn a_change_during_a_listing_makes_the_next_lookup_list_again() {
    let changed: Cell<bool> = Cell::new(false);
    let mut cache = AddressCache::new(Some(|| changed.replace(false)));
    let listings: Cell<usize> = Cell::new(0);
    // The host notifies a change while the first listing runs, which may have missed it.
    let list = || {
        listings.set(listings.get() + 1);
        changed.set(listings.get() == 1);
        Ok(BEFORE.to_vec())
    };
    for _ in 0..3 {
        assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    }
    assert_eq!(listings.get(), 2);
}

#[test]
fn a_failed_listing_is_not_kept() {
    let mut cache = AddressCache::new(Some(|| false));
    assert_eq!(cache.lookup(|| Err(LISTING_ERROR)), Err(LISTING_ERROR));
    let listings: Cell<usize> = Cell::new(0);
    let list = || {
        listings.set(listings.get() + 1);
        Ok(BEFORE.to_vec())
    };
    assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    assert_eq!(listings.get(), 1);
}

#[test]
fn addresses_are_listed_for_each_lookup_without_notifications() {
    let mut cache: AddressCache<fn() -> bool> = AddressCache::new(None);
    let listings: Cell<usize> = Cell::new(0);
    let list = || {
        listings.set(listings.get() + 1);
        Ok(BEFORE.to_vec())
    };
    for _ in 0..3 {
        assert_eq!(cache.lookup(list), Ok(BEFORE.to_vec()));
    }
    assert_eq!(listings.get(), 3);
}
