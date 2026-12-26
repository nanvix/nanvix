// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! FAT volumes: an image, its layout, and the allocation of its clusters.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::Fat32Error,
    fat::{
        boot_sector::{
            BootSector,
            BOOT_SECTOR_SIZE,
            FIRST_CLUSTER,
        },
        image::Image,
        table::{
            self,
            ClusterEntry,
        },
    },
};
use ::core::cell::Cell;

//==================================================================================================
// Constants
//==================================================================================================

/// Offsets and signatures of the fields of an FS Information Sector.
mod fs_info {
    /// Offset of the signature at the start of the sector.
    pub(super) const LEAD_SIGNATURE: usize = 0;
    /// Offset of the signature before the fields.
    pub(super) const STRUCT_SIGNATURE: usize = 484;
    /// Offset of the number of free clusters.
    pub(super) const FREE_COUNT: usize = 488;
    /// Offset of the cluster from which to search for a free cluster.
    pub(super) const NEXT_FREE: usize = 492;
    /// Offset of the signature at the end of the sector.
    pub(super) const TRAIL_SIGNATURE: usize = 508;
    /// Signatures, by offset.
    pub(super) const SIGNATURES: [(usize, u32); 3] = [
        (LEAD_SIGNATURE, 0x4161_5252),
        (STRUCT_SIGNATURE, 0x6141_7272),
        (TRAIL_SIGNATURE, 0xAA55_0000),
    ];
}

//==================================================================================================
// Structures
//==================================================================================================

/// A FAT volume: an image, the layout that its boot sector describes, and the allocation of its
/// clusters.
///
/// # Free Clusters
///
/// The volume counts its free clusters in its allocation table the first time that it needs to
/// know their number, and keeps the number up to date from then on. The number that the FS
/// Information Sector of a FAT32 volume holds is only a hint, which other implementations may have
/// left stale, so the volume does not read it, but it writes the number and the cluster from which
/// it searches for a free cluster there, for the implementations that read them.
#[derive(Debug)]
pub(crate) struct Volume {
    /// Image of the volume.
    image: Image,
    /// Layout of the volume.
    boot: BootSector,
    /// Number of free clusters, once counted.
    free_clusters: Cell<Option<u32>>,
    /// Cluster from which to search for a free cluster.
    next_free: Cell<u32>,
}

/// Iterator over the clusters of a chain.
///
/// It fails with [`Fat32Error::IoError`] if the chain leads to a free, bad or invalid entry, or if
/// it has more clusters than the volume, which means that it loops.
pub(crate) struct Chain<'a> {
    /// Volume that holds the chain.
    volume: &'a Volume,
    /// Next cluster of the chain, if any.
    next: Option<u32>,
    /// Number of clusters that the chain can still have.
    budget: u32,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Volume {
    /// Opens the volume that an image holds.
    ///
    /// # Parameters
    ///
    /// - `image`: The image.
    ///
    /// # Returns
    ///
    /// The volume.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the image does not hold a valid FAT volume.
    pub(crate) fn new(image: Image) -> Result<Self, Fat32Error> {
        let sector: [u8; BOOT_SECTOR_SIZE] = image.read_array(0)?;
        let boot: BootSector = BootSector::parse(&sector, image.len())?;
        let volume: Self = Self {
            image,
            boot,
            free_clusters: Cell::new(None),
            next_free: Cell::new(FIRST_CLUSTER),
        };
        if let Some(next_free) = volume.read_fs_info(fs_info::NEXT_FREE) {
            if (FIRST_CLUSTER..=volume.boot.max_cluster()).contains(&next_free) {
                volume.next_free.set(next_free);
            }
        }
        Ok(volume)
    }

    /// Returns the image of the volume.
    pub(crate) fn image(&self) -> &Image {
        &self.image
    }

    /// Returns the layout of the volume.
    pub(crate) fn boot(&self) -> &BootSector {
        &self.boot
    }

    /// Reads the entry of a cluster.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the cluster is not in the data region.
    pub(crate) fn entry(&self, cluster: u32) -> Result<ClusterEntry, Fat32Error> {
        table::read_entry(&self.image, &self.boot, cluster)
    }

    /// Returns the cluster that follows a cluster in its chain.
    ///
    /// # Returns
    ///
    /// The next cluster, or `None` if the cluster ends its chain.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the cluster is not in the data region, or is not in a chain.
    pub(crate) fn next_cluster(&self, cluster: u32) -> Result<Option<u32>, Fat32Error> {
        match self.entry(cluster)? {
            ClusterEntry::Next(next) => Ok(Some(next)),
            ClusterEntry::End => Ok(None),
            ClusterEntry::Free | ClusterEntry::Bad | ClusterEntry::Invalid => {
                Err(Fat32Error::IoError)
            },
        }
    }

    /// Returns an iterator over the clusters of the chain that starts with a cluster.
    pub(crate) fn chain(&self, first: u32) -> Chain<'_> {
        Chain {
            volume: self,
            next: Some(first),
            budget: self.boot.cluster_count(),
        }
    }

    /// Returns the number of free clusters, which it counts the first time.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::IoError`] if the allocation table cannot be read.
    pub(crate) fn free_clusters(&self) -> Result<u32, Fat32Error> {
        if let Some(free) = self.free_clusters.get() {
            return Ok(free);
        }
        let mut free: u32 = 0;
        for cluster in FIRST_CLUSTER..=self.boot.max_cluster() {
            if self.entry(cluster)? == ClusterEntry::Free {
                free += 1;
            }
        }
        self.free_clusters.set(Some(free));
        Ok(free)
    }

    /// Allocates a cluster, at the end of a chain or as a chain of its own.
    ///
    /// # Description
    ///
    /// The cluster that follows `last` is allocated if it is free, so that the data of a file that
    /// grows stays contiguous when it can. Otherwise, the search for a free cluster starts after the
    /// cluster that was allocated last, and wraps around. The contents of the cluster are left as
    /// they are.
    ///
    /// # Parameters
    ///
    /// - `last`: The last cluster of the chain to extend, if any.
    ///
    /// # Returns
    ///
    /// The cluster, which ends its chain.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::InvalidArgument`] if `last` does not end a chain.
    /// - [`Fat32Error::NoSpace`] if no cluster is free.
    /// - [`Fat32Error::ReadOnly`] if the image is read-only.
    /// - [`Fat32Error::IoError`] if `last` is not in the data region, or if the allocation table
    ///   cannot be read or written.
    pub(crate) fn allocate(&self, last: Option<u32>) -> Result<u32, Fat32Error> {
        if !self.image.is_writable() {
            return Err(Fat32Error::ReadOnly);
        }
        // Check the chain first, so that a cluster is never allocated and then left unlinked.
        if let Some(last) = last {
            if self.entry(last)? != ClusterEntry::End {
                return Err(Fat32Error::InvalidArgument);
            }
        }
        let free: u32 = self.free_clusters()?;
        if free == 0 {
            return Err(Fat32Error::NoSpace);
        }
        let max: u32 = self.boot.max_cluster();
        let after_last: Option<u32> = last
            .and_then(|last: u32| last.checked_add(1))
            .filter(|&cluster: &u32| cluster <= max);
        let start: u32 = self.next_free.get();
        let mut candidates = after_last
            .into_iter()
            .chain(start..=max)
            .chain(FIRST_CLUSTER..start);
        let cluster: u32 = loop {
            match candidates.next() {
                Some(cluster) if self.entry(cluster)? == ClusterEntry::Free => break cluster,
                Some(_) => {},
                None => return Err(Fat32Error::NoSpace),
            }
        };

        self.set_entry(cluster, ClusterEntry::End)?;
        if let Some(last) = last {
            self.set_entry(last, ClusterEntry::Next(cluster))?;
        }
        self.next_free.set(if cluster < max {
            cluster + 1
        } else {
            FIRST_CLUSTER
        });
        self.set_free_clusters(free.saturating_sub(1))?;
        Ok(cluster)
    }

    /// Ends a chain at a cluster, and frees the clusters that followed it.
    ///
    /// The clusters that follow are checked before anything changes, so that a chain whose tail is
    /// not valid, or leads back to the cluster, is left as it is.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the image is read-only.
    /// - [`Fat32Error::IoError`] if the cluster is not in a chain, or if the clusters that followed
    ///   it are not a valid chain.
    pub(crate) fn cut_chain(&self, last: u32) -> Result<(), Fat32Error> {
        if !self.image.is_writable() {
            return Err(Fat32Error::ReadOnly);
        }
        if let Some(next) = self.next_cluster(last)? {
            for cluster in self.chain(next) {
                if cluster? == last {
                    return Err(Fat32Error::IoError);
                }
            }
            self.set_entry(last, ClusterEntry::End)?;
            self.free_chain(next)?;
        }
        Ok(())
    }

    /// Frees the clusters of the chain that starts with a cluster.
    ///
    /// # Description
    ///
    /// The whole chain is checked before any cluster is freed, so that a chain that is not valid is
    /// left as it is, and whoever holds it is not left with clusters that another chain may get.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::ReadOnly`] if the image is read-only.
    /// - [`Fat32Error::IoError`] if the chain is not valid, or if the allocation table cannot be
    ///   read or written.
    pub(crate) fn free_chain(&self, first: u32) -> Result<(), Fat32Error> {
        if !self.image.is_writable() {
            return Err(Fat32Error::ReadOnly);
        }
        let count: u32 = self
            .chain(first)
            .try_fold(0, |count: u32, cluster: Result<u32, Fat32Error>| {
                cluster.map(|_| count + 1)
            })?;
        let free: u32 = self.free_clusters()?;
        // The chain is valid, so the walk ends.
        let mut next: Option<u32> = Some(first);
        while let Some(cluster) = next {
            next = self.next_cluster(cluster)?;
            self.set_entry(cluster, ClusterEntry::Free)?;
        }
        self.set_free_clusters(free + count)
    }

    /// Writes the entry of a cluster.
    fn set_entry(&self, cluster: u32, entry: ClusterEntry) -> Result<(), Fat32Error> {
        table::write_entry(&self.image, &self.boot, cluster, entry)
    }

    /// Records the number of free clusters, and writes it to the FS Information Sector along with
    /// the cluster from which to search for a free cluster.
    fn set_free_clusters(&self, free: u32) -> Result<(), Fat32Error> {
        self.free_clusters.set(Some(free));
        if let Some(offset) = self.fs_info_offset() {
            self.image.write_u32(offset + fs_info::FREE_COUNT, free)?;
            self.image
                .write_u32(offset + fs_info::NEXT_FREE, self.next_free.get())?;
        }
        Ok(())
    }

    /// Reads a field of the FS Information Sector, if the volume has a valid one.
    fn read_fs_info(&self, field: usize) -> Option<u32> {
        self.fs_info_offset()
            .and_then(|offset: usize| self.image.read_u32(offset + field).ok())
    }

    /// Returns the offset of the FS Information Sector, if the volume has a valid one.
    fn fs_info_offset(&self) -> Option<usize> {
        self.boot.fs_info_offset().filter(|&offset: &usize| {
            fs_info::SIGNATURES
                .iter()
                .all(|&(field, signature): &(usize, u32)| {
                    self.image.read_u32(offset + field) == Ok(signature)
                })
        })
    }
}

impl Iterator for Chain<'_> {
    type Item = Result<u32, Fat32Error>;

    fn next(&mut self) -> Option<Self::Item> {
        let cluster: u32 = self.next.take()?;
        if self.budget == 0 {
            return Some(Err(Fat32Error::IoError));
        }
        self.budget -= 1;
        match self.volume.next_cluster(cluster) {
            Ok(next) => {
                self.next = next;
                Some(Ok(cluster))
            },
            Err(error) => Some(Err(error)),
        }
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
#[allow(clippy::expect_used)]
mod tests;
