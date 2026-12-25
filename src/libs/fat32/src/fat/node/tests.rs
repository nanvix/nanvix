// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Returns the number of a node.
fn number(table: &NodeTable, index: NodeIndex) -> u64 {
    table.get(index).expect("node").number
}

/// Tests that nodes are found by the location of their entries, keep their numbers when they move,
/// and that numbers are never given twice.
#[test]
fn numbers_nodes_and_follows_their_entries() {
    let mut table: NodeTable = NodeTable::new(ShortEntry::default());
    let entry: ShortEntry = ShortEntry {
        name: *b"A       TXT",
        ..ShortEntry::default()
    };
    assert_eq!(number(&table, ROOT), ROOT_NUMBER);
    let a: NodeIndex = table.find_or_insert(100, &entry);
    let b: NodeIndex = table.find_or_insert(200, &entry);
    assert_eq!(table.find_or_insert(100, &entry), a, "same entry, same node");
    let (number_a, number_b): (u64, u64) = (number(&table, a), number(&table, b));
    assert!(number_a != number_b && number_a > ROOT_NUMBER && number_b > ROOT_NUMBER);

    // A node keeps its number when its entry moves, and a new entry where it was gets a new node.
    table.relocate(a, Some(300)).expect("move");
    table.relocate(a, Some(300)).expect("move in place");
    assert_eq!(table.find_or_insert(300, &entry), a);
    assert_eq!(number(&table, a), number_a);
    let c: NodeIndex = table.find_or_insert(100, &entry);
    assert!(c != a && number(&table, c) > number_b, "new node at the old location");
    assert_eq!(table.relocate(a, Some(200)), Err(Fat32Error::IoError), "location of another node");

    // Detached and removed nodes give up their locations, and their numbers are not given again.
    table.relocate(b, None).expect("detach");
    assert_eq!(table.get(b).map(|node: &Node| node.location), Ok(None));
    assert!(table.find_or_insert(200, &entry) != b, "new node at the location of a detached one");
    table.remove(a).expect("remove");
    assert_eq!(table.get(a), Err(Fat32Error::IoError), "removed node");
    let d: NodeIndex = table.find_or_insert(300, &entry);
    assert!(number(&table, d) > number(&table, c), "new number for the location of a removed node");
    assert_eq!(table.remove(ROOT), Err(Fat32Error::IoError), "root");
}
