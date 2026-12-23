// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::string::String;

/// Returns the name of the directory at `path`, which no mount serves.
fn name(path: &str) -> FileName {
    FileName::namespace(String::from(path))
}

/// Tests that the files opened by the same name share an identity.
#[test]
fn files_opened_by_one_name_share_an_identity() {
    let mut table: FileIdentities = FileIdentities::new();
    let first: u64 = table.reference(name("/dir/file"));
    let second: u64 = table.reference(name("/dir/file"));
    let other: u64 = table.reference(name("/dir/other"));
    assert_eq!(first, second, "one file has one identity");
    assert_ne!(first, other, "another file has another identity");
}

/// Tests that an identity lasts until its last reference is closed.
#[test]
fn identities_last_until_their_last_reference_is_closed() {
    let mut table: FileIdentities = FileIdentities::new();
    let first: u64 = table.reference(name("/file"));
    let second: u64 = table.reference(name("/file"));
    table.close(first);
    assert_eq!(table.reference(name("/file")), first, "a referenced identity should stay");
    table.close(first);
    table.close(second);
    assert_ne!(table.reference(name("/file")), first, "an identity should not be reused");
}

/// Tests that a rename carries the identities of the file and of the files under it over to their
/// new names, and leaves the files whose names only share a prefix with it alone.
#[test]
fn renames_carry_identities_over() {
    let mut table: FileIdentities = FileIdentities::new();
    let directory: u64 = table.reference(name("/dir"));
    let file: u64 = table.reference(name("/dir/file"));
    let sibling: u64 = table.reference(name("/directory"));
    table.rename(&name("/dir"), &name("/moved"));
    assert_eq!(table.reference(name("/moved")), directory, "the directory should move");
    assert_eq!(table.reference(name("/moved/file")), file, "its file should move");
    assert_eq!(table.reference(name("/directory")), sibling, "a sibling should stay");
    assert_ne!(table.reference(name("/dir/file")), file, "the old name should be free");
}

/// Tests that a rename detaches the identity of the destination that it replaces, which then keeps
/// its references under no name.
#[test]
fn renames_detach_replaced_destinations() {
    let mut table: FileIdentities = FileIdentities::new();
    let source: u64 = table.reference(name("/source"));
    let destination: u64 = table.reference(name("/destination"));
    table.rename(&name("/source"), &name("/destination"));
    assert_eq!(table.reference(name("/destination")), source, "the source should move");
    table.close(destination);
    assert_eq!(
        table.reference(name("/destination")),
        source,
        "closing the replaced destination should keep the name of the source"
    );
}

/// Tests that a removal detaches the identity of the file from its name, which a file created later
/// under the same name does not share.
#[test]
fn removals_detach_identities() {
    let mut table: FileIdentities = FileIdentities::new();
    let removed: u64 = table.reference(name("/file"));
    table.remove(&name("/file"));
    let created: u64 = table.reference(name("/file"));
    assert_ne!(created, removed, "a new file should get a new identity");
    table.close(removed);
    assert_eq!(
        table.reference(name("/file")),
        created,
        "closing the removed file should keep the name of the new one"
    );
}
