// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Directories of FAT volumes.
//!
//! A directory is the root directory region of a FAT12 or FAT16 volume, or a cluster chain. Its
//! entries are slots of [`ENTRY_SIZE`] bytes, and each of its files and directories takes a run of
//! slots: the long entries of its long name, if it has one, followed by its short entry.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        boot_sector::RootDirectory,
        dir_entry::{
            checksum,
            Entry,
            LongEntry,
            ShortEntry,
            END,
            ENTRY_SIZE,
            FREE,
            LONG_ENTRY_UNITS,
        },
        short_name,
        volume::{
            Chain,
            Volume,
        },
    },
};
use ::alloc::{
    string::String,
    vec,
    vec::Vec,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Largest number of UTF-16 units of a long name.
const MAX_LONG_NAME_UNITS: usize = 255;

/// Largest number of long entries of a long name.
const MAX_LONG_ENTRIES: u8 = 20;

/// Short names of the `.` and `..` entries of a directory.
const DOT_NAMES: [[u8; 11]; 2] = [*b".          ", *b"..         "];

/// Largest number of slots of a directory.
const MAX_SLOTS: u32 = 65_536;

//==================================================================================================
// Enumerations
//==================================================================================================

/// A directory of a volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Directory {
    /// The root directory region of a FAT12 or FAT16 volume.
    Region {
        /// Offset of the region in the image.
        offset: usize,
        /// Number of slots of the region.
        slots: u32,
    },
    /// A directory that is a cluster chain.
    Chain {
        /// First cluster of the chain.
        first_cluster: u32,
    },
}

//==================================================================================================
// Structures
//==================================================================================================

/// A file or directory of a directory: its short entry, its name, and where its slots are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NamedEntry {
    /// Long name, or the short name as text if the entry has no valid long name. A long name that
    /// holds UTF-16 that is not valid, such as an unpaired surrogate, shows U+FFFD in its place.
    pub(crate) name: String,
    /// Whether `name` spells the name of the entry exactly, which it does not if the long name holds
    /// UTF-16 that is not valid: no path spells such a long name, so lookups ignore it.
    pub(crate) exact: bool,
    /// Short entry.
    pub(crate) entry: ShortEntry,
    /// Offset of the short entry in the image.
    pub(crate) offset: usize,
    /// Index of the first slot of the entry in its directory.
    pub(crate) first_slot: u32,
    /// Number of slots of the entry: its long entries and its short entry.
    pub(crate) slot_count: u32,
}

/// Iterator over the offsets of the slots of a directory, in the image.
pub(crate) struct Slots<'a> {
    /// Volume of the directory.
    volume: &'a Volume,
    /// Clusters of the directory that follow the current run of slots, if it is a chain.
    chain: Option<Chain<'a>>,
    /// Offset of the next slot of the current run.
    next: usize,
    /// Offset where the current run of slots ends.
    end: usize,
}

/// Iterator over the files and directories of a directory, which ends at the end of the directory or
/// after it fails.
pub(crate) struct Entries<'a> {
    /// Slots of the directory.
    slots: Slots<'a>,
    /// Index of the next slot.
    index: u32,
    /// Long name that the next short entry may have.
    pending: Option<PendingName>,
}

/// A long name that is read from its long entries, last part first.
struct PendingName {
    /// UTF-16 units of the long name, padded.
    units: Vec<u16>,
    /// Checksum of the short name of the entry.
    checksum: u8,
    /// Position of the part that the last long entry held.
    position: u8,
    /// Index of the slot of the first long entry.
    first_slot: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Directory {
    /// Returns the root directory of a volume.
    pub(crate) fn root(volume: &Volume) -> Self {
        match volume.boot().root() {
            RootDirectory::Region { offset, entries } => Self::Region {
                offset,
                slots: entries,
            },
            RootDirectory::Chain { first_cluster } => Self::Chain { first_cluster },
        }
    }

    /// Returns the directory of a short entry, which is the root directory if the entry names no
    /// cluster, as the `..` entries of the directories of the root directory do.
    pub(crate) fn of(volume: &Volume, entry: &ShortEntry) -> Self {
        match entry.first_cluster(volume.boot().fat_type()) {
            0 => Self::root(volume),
            first_cluster => Self::Chain { first_cluster },
        }
    }

    /// Returns an iterator over the offsets of the slots of the directory.
    pub(crate) fn slots(self, volume: &Volume) -> Slots<'_> {
        match self {
            Self::Region { offset, slots } => Slots {
                volume,
                chain: None,
                next: offset,
                end: offset + slots as usize * ENTRY_SIZE,
            },
            Self::Chain { first_cluster } => Slots {
                volume,
                chain: Some(volume.chain(first_cluster)),
                next: 0,
                end: 0,
            },
        }
    }

    /// Returns an iterator over the files and directories of the directory, including its `.` and
    /// `..` entries, but not the label of the volume.
    pub(crate) fn entries(self, volume: &Volume) -> Entries<'_> {
        Entries {
            slots: self.slots(volume),
            index: 0,
            pending: None,
        }
    }

    /// Looks a file or directory of the directory up by name.
    ///
    /// # Description
    ///
    /// A name names an entry if it is its long name or its short name, regardless of the case of
    /// ASCII letters. The first entry that it names is found.
    ///
    /// # Parameters
    ///
    /// - `volume`: Volume of the directory.
    /// - `name`: Name to look up.
    ///
    /// # Returns
    ///
    /// The entry, or `None` if no entry has the name.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the directory cannot be read.
    pub(crate) fn find(
        self,
        volume: &Volume,
        name: &str,
    ) -> Result<Option<NamedEntry>, Fat32Error> {
        for entry in self.entries(volume) {
            let entry: NamedEntry = entry?;
            if entry.is_named(name) {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// Returns whether the directory has no entries but `.` and `..`.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the directory cannot be read.
    pub(crate) fn is_empty(self, volume: &Volume) -> Result<bool, Fat32Error> {
        for entry in self.entries(volume) {
            if !entry?.is_dot() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Finds a run of free slots, and grows the directory if it has none.
    ///
    /// # Description
    ///
    /// The run is the first one of `count` slots that are free, or that follow the end of the
    /// directory. A directory that is a cluster chain grows by as many clusters as it takes, which
    /// are zeroed, as their slots must follow the end of the directory, up to [`MAX_SLOTS`] slots:
    /// by all of them, or by none if the volume has too few free clusters. A run that takes the end
    /// mark of the directory marks the end after itself.
    ///
    /// # Parameters
    ///
    /// - `volume`: Volume of the directory.
    /// - `count`: Number of slots of the run.
    ///
    /// # Returns
    ///
    /// The index of the first slot of the run.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NoSpace`] if the directory has no such run and cannot grow.
    /// - [`Fat32Error::IoError`] if the directory cannot be read or written.
    /// - [`Fat32Error::ReadOnly`] if the directory must grow and the volume is read-only.
    pub(crate) fn allocate_slots(self, volume: &Volume, count: u32) -> Result<u32, Fat32Error> {
        let mut run: u32 = 0;
        let mut index: u32 = 0;
        let mut ended: bool = false;
        let mut slots: Slots<'_> = self.slots(volume);
        while run < count {
            // The run starts at `index - run`, and must end within the largest directory.
            if u64::from(index - run) + u64::from(count) > u64::from(MAX_SLOTS) {
                return Err(Fat32Error::NoSpace);
            }
            let Some(offset) = slots.next() else {
                // The run goes past the end of the directory, which grows by zeroed clusters.
                let Self::Chain { first_cluster } = self else {
                    return Err(Fat32Error::NoSpace);
                };
                let size: usize = volume.boot().cluster_size() as usize;
                let clusters: u32 = (count - run).div_ceil((size / ENTRY_SIZE) as u32);
                if volume.free_clusters()? < clusters {
                    return Err(Fat32Error::NoSpace);
                }
                let mut last: u32 = volume
                    .chain(first_cluster)
                    .last()
                    .transpose()?
                    .ok_or(Fat32Error::IoError)?;
                for _ in 0..clusters {
                    last = volume.allocate(Some(last))?;
                    volume
                        .image()
                        .fill(volume.boot().cluster_offset(last)?, size, 0)?;
                }
                return Ok(index - run);
            };
            let offset: usize = offset?;
            if !ended {
                let first: u8 = volume.image().read_array::<1>(offset)?[0];
                ended = first == END;
                run = if ended || first == FREE { run + 1 } else { 0 };
            } else {
                run += 1;
            }
            index += 1;
        }
        // A run that takes the end mark puts it back after itself, as other implementations may
        // leave stale entries past the mark, which would show once the run is written.
        if ended {
            if let Some(offset) = slots.next().transpose()? {
                volume.image().write(offset, &[END])?;
            }
        }
        Ok(index - count)
    }

    /// Writes entries to consecutive slots of the directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the directory has not as many slots, or cannot be written.
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    pub(crate) fn write_slots(
        self,
        volume: &Volume,
        first_slot: u32,
        entries: &[[u8; ENTRY_SIZE]],
    ) -> Result<(), Fat32Error> {
        let mut slots = self.slots(volume).skip(first_slot as usize);
        for entry in entries {
            let offset: usize = slots.next().ok_or(Fat32Error::IoError)??;
            volume.image().write(offset, entry)?;
        }
        Ok(())
    }

    /// Frees consecutive slots of the directory.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the directory has not as many slots, or cannot be written.
    /// - [`Fat32Error::ReadOnly`] if the volume is read-only.
    pub(crate) fn free_slots(
        self,
        volume: &Volume,
        first_slot: u32,
        count: u32,
    ) -> Result<(), Fat32Error> {
        let mut slots = self.slots(volume).skip(first_slot as usize);
        for _ in 0..count {
            let offset: usize = slots.next().ok_or(Fat32Error::IoError)??;
            volume.image().write(offset, &[FREE])?;
        }
        Ok(())
    }
}

impl NamedEntry {
    /// Returns whether the entry is the `.` or the `..` entry of its directory, by its short name.
    pub(crate) fn is_dot(&self) -> bool {
        DOT_NAMES.contains(&self.entry.name)
    }

    /// Returns whether a name is the long name or the short name of the entry, regardless of the
    /// case of ASCII letters. A long name that is not spelled exactly names nothing (see
    /// [`NamedEntry::exact`]).
    pub(crate) fn is_named(&self, name: &str) -> bool {
        (self.exact && self.name.eq_ignore_ascii_case(name))
            || short_name::decode(&self.entry.name, self.entry.case).eq_ignore_ascii_case(name)
    }
}

impl Iterator for Slots<'_> {
    type Item = Result<usize, Fat32Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            let cluster: Result<u32, Fat32Error> = self.chain.as_mut()?.next()?;
            match cluster.and_then(|cluster: u32| self.volume.boot().cluster_offset(cluster)) {
                Ok(offset) => {
                    self.next = offset;
                    self.end = offset + self.volume.boot().cluster_size() as usize;
                },
                Err(error) => {
                    self.chain = None;
                    return Some(Err(error));
                },
            }
        }
        let offset: usize = self.next;
        self.next += ENTRY_SIZE;
        Some(Ok(offset))
    }
}

impl Entries<'_> {
    /// Reads the next slot, and returns the file or directory that it completes, if any.
    ///
    /// # Returns
    ///
    /// `None` at the end of the directory, and `Some(None)` if the slot completes no entry.
    fn step(&mut self) -> Result<Option<Option<NamedEntry>>, Fat32Error> {
        let Some(offset) = self.slots.next().transpose()? else {
            return Ok(None);
        };
        let index: u32 = self.index;
        self.index += 1;
        match Entry::decode(&self.slots.volume.image().read_array(offset)?) {
            Entry::End => Ok(None),
            Entry::Free => {
                self.pending = None;
                Ok(Some(None))
            },
            Entry::Long(long) => {
                self.pending = PendingName::extend(self.pending.take(), &long, index);
                Ok(Some(None))
            },
            Entry::Short(entry) if entry.is_volume_label() => {
                self.pending = None;
                Ok(Some(None))
            },
            Entry::Short(entry) => {
                let long: Option<(String, bool, u32)> = self
                    .pending
                    .take()
                    .and_then(|pending: PendingName| pending.finish(checksum(&entry.name)));
                let (name, exact, first_slot): (String, bool, u32) = long
                    .unwrap_or_else(|| (short_name::decode(&entry.name, entry.case), true, index));
                Ok(Some(Some(NamedEntry {
                    name,
                    exact,
                    entry,
                    offset,
                    first_slot,
                    slot_count: index - first_slot + 1,
                })))
            },
        }
    }
}

impl Iterator for Entries<'_> {
    type Item = Result<NamedEntry, Fat32Error>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let step: Result<Option<Option<NamedEntry>>, Fat32Error> = self.step();
            if !matches!(step, Ok(Some(_))) {
                // Stop at the end, or at the first error, after which no slot can be found.
                self.slots.chain = None;
                self.slots.next = self.slots.end;
            }
            match step {
                Ok(Some(Some(entry))) => return Some(Ok(entry)),
                Ok(Some(None)) => {},
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
            }
        }
    }
}

impl PendingName {
    /// Adds a long entry to the long name that its predecessors hold, and returns the long name,
    /// which a long entry that does not go on with it drops, as an orphan.
    ///
    /// # Parameters
    ///
    /// - `pending`: The long name that the predecessors of the long entry hold, if any.
    /// - `long`: The long entry.
    /// - `index`: Index of the slot of the long entry.
    fn extend(pending: Option<Self>, long: &LongEntry, index: u32) -> Option<Self> {
        let position: u8 = long.position();
        let mut pending: Self = if long.is_last() {
            if !(1..=MAX_LONG_ENTRIES).contains(&position) {
                return None;
            }
            Self {
                units: vec![0; usize::from(position) * LONG_ENTRY_UNITS],
                checksum: long.checksum,
                position: position + 1,
                first_slot: index,
            }
        } else {
            pending.filter(|pending: &Self| {
                pending.checksum == long.checksum && position + 1 == pending.position
            })?
        };
        let start: usize = (usize::from(position) - 1) * LONG_ENTRY_UNITS;
        pending.units[start..start + LONG_ENTRY_UNITS].copy_from_slice(&long.units);
        pending.position = position;
        Some(pending)
    }

    /// Returns the long name, whether it is valid UTF-16, which it shows as U+FFFD where it is not,
    /// and the index of the slot of its first long entry, if it is whole, has 1 to 255 UTF-16 units,
    /// is neither `.` nor `..`, and belongs to the short name of the given checksum.
    fn finish(self, checksum: u8) -> Option<(String, bool, u32)> {
        if self.position != 1 || self.checksum != checksum {
            return None;
        }
        let len: usize = self
            .units
            .iter()
            .position(|&unit: &u16| unit == 0)
            .unwrap_or(self.units.len());
        let units: &[u16] = &self.units[..len];
        let (name, exact): (String, bool) = match String::from_utf16(units) {
            Ok(name) => (name, true),
            Err(_) => (String::from_utf16_lossy(units), false),
        };
        // A long name of `.` or `..` would pass a file for an entry of its directory.
        let valid: bool =
            (1..=MAX_LONG_NAME_UNITS).contains(&len) && !matches!(name.as_str(), "." | "..");
        valid.then_some((name, exact, self.first_slot))
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
