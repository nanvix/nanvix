// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::cpu::acpi::AcpiSdtHeader;

//==================================================================================================
// MADT
//==================================================================================================

///
/// # Description
///
/// A structure that describes the Multiple APIC Description Table (MADT).
///
#[repr(C, packed)]
pub struct Madt {
    /// Standard ACPI System Description Table header
    pub header: AcpiSdtHeader,
    /// Physical address at which each processor can access its local APIC
    pub local_apic_addr: u32,
    /// Flags.
    pub flags: u32,
    /// Start of the MADT entries
    pub entries: [u32; 0], // This is a zero-length array used for variable-sized struct
}
::static_assert::assert_eq_size!(Madt, Madt::_SIZE);

impl Madt {
    /// Size of the MADT table.
    const _SIZE: usize = core::mem::size_of::<AcpiSdtHeader>() + 8;

    /// PC-AT compatible flag.
    /// If set, the system also has a PCT-AT compatible dual-8259 setup.
    pub const PCAT_COMPAT: u32 = 1 << 0;
}

//==================================================================================================
// MADT Entry Type
//==================================================================================================

///
/// # Description
///
/// An enumeration that defines the types of entries in the MADT table
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum MadtEntryType {
    LocalApic = 0,
    IoApic = 1,
    IoApicSourceOverride = 2,
    IoApicNmi = 3,
    LocalApicNmi = 4,
    LocalApicAddressOverride = 5,
    LocalX2Apic = 9,
}

impl From<u8> for MadtEntryType {
    fn from(entry_type: u8) -> Self {
        match entry_type {
            0 => MadtEntryType::LocalApic,
            1 => MadtEntryType::IoApic,
            2 => MadtEntryType::IoApicSourceOverride,
            3 => MadtEntryType::IoApicNmi,
            4 => MadtEntryType::LocalApicNmi,
            5 => MadtEntryType::LocalApicAddressOverride,
            9 => MadtEntryType::LocalX2Apic,
            _ => MadtEntryType::LocalApic,
        }
    }
}
//==================================================================================================
// MADT Entry Header
//==================================================================================================

///
/// # Description
///
/// A structure that describes the header of a MADT entry.
///
#[repr(C, packed)]
pub struct MadtEntryHeader {
    pub typ: u8,
    /// Length includes this header + body.
    pub len: u8,
}

impl MadtEntryHeader {
    /// Size of the entry header.
    const _SIZE: usize = 2;

    pub unsafe fn from_ptr(ptr: *const MadtEntryHeader) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT entry header.
        unsafe {
            Self {
                typ: (*ptr).typ,
                len: (*ptr).len,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryHeader, MadtEntryHeader::_SIZE);

//==================================================================================================
// MADT Local APIC Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes a Local APIC entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryLocalApic {
    pub header: MadtEntryHeader,
    pub processor_id: u8,
    pub apic_id: u8,
    pub flags: u32,
}

impl MadtEntryLocalApic {
    /// Size of the Local APIC entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 6;

    ///
    /// Enabled flag.
    ///
    /// If this bit is set the processor is ready for use. If this bit is clear and
    /// the Online Capable bit is set, system hardware supports enabling this
    /// processor during OS runtime. If this bit is clear and the Online Capable bit
    /// is also clear, this processor is unusable, and OSPM shall ignore the
    /// contents of the Processor Local APIC Structure.
    pub const ENABLED: u32 = 1 << 0;

    ///
    /// Online Capable flag.
    ///
    /// The information conveyed by this bit depends on the value of the Enabled
    /// bit. If the Enabled bit is set, this bit is reserved and must be zero.
    /// Otherwise, if this this bit is set, system hardware supports enabling
    /// this processor during OS runtime.
    ///
    pub const ONLINE_CAPABLE: u32 = 1 << 1;

    pub unsafe fn from_ptr(ptr: *const MadtEntryLocalApic) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT Local APIC entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                processor_id: (*ptr).processor_id,
                apic_id: (*ptr).apic_id,
                flags: (*ptr).flags,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryLocalApic, MadtEntryLocalApic::_SIZE);

//==================================================================================================
// MADT IO APIC Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes an I/O APIC entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryIoApic {
    pub header: MadtEntryHeader,
    pub io_apic_id: u8,
    pub reserved: u8,
    pub io_apic_addr: u32,
    pub global_sys_int_base: u32,
}

impl MadtEntryIoApic {
    /// Size of the I/O APIC entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 10;

    pub unsafe fn from_ptr(ptr: *const MadtEntryIoApic) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT I/O APIC entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                io_apic_id: (*ptr).io_apic_id,
                reserved: (*ptr).reserved,
                io_apic_addr: (*ptr).io_apic_addr,
                global_sys_int_base: (*ptr).global_sys_int_base,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryIoApic, MadtEntryIoApic::_SIZE);

//==================================================================================================
// MADT Source Override Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes a source override entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryIoApicSourceOverride {
    pub header: MadtEntryHeader,
    pub bus: u8,
    pub source: u8,
    pub global_sys_int: u32,
    pub flags: u16,
}

impl MadtEntryIoApicSourceOverride {
    /// Size of the Source Override entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 8;

    pub unsafe fn from_ptr(ptr: *const MadtEntryIoApicSourceOverride) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT source override entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                bus: (*ptr).bus,
                source: (*ptr).source,
                global_sys_int: (*ptr).global_sys_int,
                flags: (*ptr).flags,
            }
        }
    }
}
::static_assert::assert_eq_size!(
    MadtEntryIoApicSourceOverride,
    MadtEntryIoApicSourceOverride::_SIZE
);

//==================================================================================================
// MADT NMI Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes an NMI entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryIoApicNmi {
    pub header: MadtEntryHeader,
    pub io_apic_id: u8,
    pub reserved: u8,
    pub flags: u16,
    pub global_sys_int: u32,
}

impl MadtEntryIoApicNmi {
    /// Size of the NMI entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 8;

    pub unsafe fn from_ptr(ptr: *const MadtEntryIoApicNmi) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT NMI entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                io_apic_id: (*ptr).io_apic_id,
                reserved: (*ptr).reserved,
                flags: (*ptr).flags,
                global_sys_int: (*ptr).global_sys_int,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryIoApicNmi, MadtEntryIoApicNmi::_SIZE);

//==================================================================================================
// MADT Local APIC NMI Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes a Local APIC NMI entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryLocalApicNmi {
    pub header: MadtEntryHeader,
    pub processor_id: u8,
    pub flags: u16,
    pub local_apic_lint: u8,
}

impl MadtEntryLocalApicNmi {
    /// Size of the Local APIC NMI entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 4;

    pub unsafe fn from_ptr(ptr: *const MadtEntryLocalApicNmi) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT Local APIC NMI entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                processor_id: (*ptr).processor_id,
                flags: (*ptr).flags,
                local_apic_lint: (*ptr).local_apic_lint,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryLocalApicNmi, MadtEntryLocalApicNmi::_SIZE);

//==================================================================================================
// MADT Local X2APIC Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes a Local X2APIC entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtLocalApicAddressOverride {
    pub header: MadtEntryHeader,
    pub reserved: u16,
    pub local_apic_address: u64,
}

impl MadtLocalApicAddressOverride {
    /// Size of the Local X2APIC entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 10;

    pub unsafe fn from_ptr(ptr: *const MadtLocalApicAddressOverride) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT Local APIC address
        // override entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                reserved: (*ptr).reserved,
                local_apic_address: (*ptr).local_apic_address,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtLocalApicAddressOverride, MadtLocalApicAddressOverride::_SIZE);

//==================================================================================================
// MADT Local X2APIC Entry
//==================================================================================================

///
/// # Description
///
/// A structure that describes a Local X2APIC entry in the MADT.
///
#[repr(C, packed)]
pub struct MadtEntryLocalX2Apic {
    pub header: MadtEntryHeader,
    pub reserved: u16,
    pub x2apic_id: u32,
    pub flags: u32,
    pub acpi_processor_uid: u32,
}

impl MadtEntryLocalX2Apic {
    /// Size of the Local X2APIC entry.
    const _SIZE: usize = MadtEntryHeader::_SIZE + 14;

    pub unsafe fn from_ptr(ptr: *const MadtEntryLocalX2Apic) -> Self {
        // SAFETY: the caller guarantees that `ptr` points to a readable MADT Local X2APIC entry.
        unsafe {
            Self {
                header: MadtEntryHeader::from_ptr(ptr as *const MadtEntryHeader),
                reserved: (*ptr).reserved,
                x2apic_id: (*ptr).x2apic_id,
                flags: (*ptr).flags,
                acpi_processor_uid: (*ptr).acpi_processor_uid,
            }
        }
    }
}
::static_assert::assert_eq_size!(MadtEntryLocalX2Apic, MadtEntryLocalX2Apic::_SIZE);
