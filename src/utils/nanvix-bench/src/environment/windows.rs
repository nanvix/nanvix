// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    CPU_FREQUENCY_CHECK,
    Check,
    CpuAffinity,
    HYPERVISOR_CHECK,
    check_background_load,
    check_cpu_affinity,
    sample_cpu_utilization,
};
use ::std::{
    ffi::c_void,
    mem,
    ptr,
    time::Duration,
};
use ::windows::{
    Wdk::System::SystemInformation::NtQueryTimerResolution,
    Win32::{
        Foundation::{
            FILETIME,
            HLOCAL,
            LocalFree,
            NTSTATUS,
            WIN32_ERROR,
        },
        System::{
            Hypervisor,
            Power,
            SystemServices,
            Threading,
        },
    },
    core::GUID,
};

/// Name of the check of the resolution of the system timer.
const TIMER_RESOLUTION_CHECK: &str = "timer-resolution";

/// Minimum processor state (in percent) that keeps processors at their highest performance state.
const FULL_PROCESSOR_STATE: u32 = 100;

/// Timer resolution units (100 nanoseconds) per millisecond.
const TIMER_UNITS_PER_MS: u32 = 10_000;

/// `ACLineStatus` of a host that runs on battery power.
const AC_LINE_OFFLINE: u8 = 0;

/// `ACLineStatus` of a host that runs on AC power.
const AC_LINE_ONLINE: u8 = 1;

/// Remediation hint for nanvix-bench running on every CPU (`-hwloc` does not pin on Windows).
const PIN_HINT: &str = "launch nanvix-bench with a CPU affinity mask (start /affinity in cmd)";

/// Runs the environment checks of a Windows host, sampling the background load for `interval`.
pub(super) fn checks(interval: Duration) -> Vec<Check> {
    vec![
        check_power_plan(probe_min_processor_state()),
        check_timer_resolution(probe_timer_resolution()),
        check_cpu_affinity(probe_affinity(), PIN_HINT),
        check_whp(),
        check_background_load(sample_cpu_utilization(read_cpu_times, interval)),
    ]
}

/// Checks that the active power plan keeps processors at their highest performance state, given
/// its minimum processor state (in percent).
fn check_power_plan(probe: Result<u32, String>) -> Check {
    match probe {
        Ok(state) if state >= FULL_PROCESSOR_STATE => {
            Check::ok(CPU_FREQUENCY_CHECK, format!("power plan keeps processors at {state}%"))
        },
        Ok(state) => Check::warning(
            CPU_FREQUENCY_CHECK,
            format!("power plan lets processors slow down to {state}%"),
            "select the High performance power plan (powercfg /setactive SCHEME_MIN), or run \
             scripts\\bench\\bench-setup.ps1 as administrator",
        ),
        Err(reason) => Check::unknown(CPU_FREQUENCY_CHECK, reason),
    }
}

/// Checks that the system timer supports the 1 ms resolution that the WHP backend requests while
/// VMs run, given the finest and the current resolution (in 100-nanosecond units).
fn check_timer_resolution(probe: Result<(u32, u32), String>) -> Check {
    let (finest, current): (u32, u32) = match probe {
        Ok(resolutions) => resolutions,
        Err(reason) => return Check::unknown(TIMER_RESOLUTION_CHECK, reason),
    };
    let detail: String = format!(
        "finest {:.3} ms, current {:.3} ms",
        f64::from(finest) / f64::from(TIMER_UNITS_PER_MS),
        f64::from(current) / f64::from(TIMER_UNITS_PER_MS)
    );
    if finest <= TIMER_UNITS_PER_MS {
        return Check::ok(TIMER_RESOLUTION_CHECK, detail);
    }
    let hint: &str = "use a host whose system timer supports a 1 ms resolution";
    Check::warning(TIMER_RESOLUTION_CHECK, detail, hint)
}

/// Checks that the Windows Hypervisor Platform is available.
fn check_whp() -> Check {
    // SAFETY: `WHV_CAPABILITY` is a plain C union, for which all-zero bytes are valid.
    let mut capability: Hypervisor::WHV_CAPABILITY = unsafe { mem::zeroed() };
    let size: u32 = mem::size_of::<Hypervisor::WHV_CAPABILITY>() as u32;
    // SAFETY: `capability` is a writable buffer of `size` bytes, and `HypervisorPresent` is the
    // union member that `WHvCapabilityCodeHypervisorPresent` fills in.
    let present: Result<bool, ::windows::core::Error> = unsafe {
        Hypervisor::WHvGetCapability(
            Hypervisor::WHvCapabilityCodeHypervisorPresent,
            (&raw mut capability).cast::<c_void>(),
            size,
            None,
        )
        .map(|()| capability.HypervisorPresent.as_bool())
    };
    match present {
        Ok(true) => {
            Check::ok(HYPERVISOR_CHECK, "Windows Hypervisor Platform is available".to_string())
        },
        Ok(false) => Check::warning(
            HYPERVISOR_CHECK,
            "Windows Hypervisor Platform is not available".to_string(),
            "enable the Windows Hypervisor Platform optional feature and reboot",
        ),
        Err(error) => {
            Check::unknown(HYPERVISOR_CHECK, format!("WHvGetCapability() failed: {error}"))
        },
    }
}

/// Reads the minimum processor state (in percent) of the active power plan, for the current power
/// source.
fn probe_min_processor_state() -> Result<u32, String> {
    let mut scheme_ptr: *mut GUID = ptr::null_mut();
    // SAFETY: `scheme_ptr` is a valid out pointer.
    unsafe { Power::PowerGetActiveScheme(None, &raw mut scheme_ptr) }
        .ok()
        .map_err(|error| format!("PowerGetActiveScheme() failed: {error}"))?;
    if scheme_ptr.is_null() {
        return Err("PowerGetActiveScheme() returned no power plan".to_string());
    }
    // SAFETY: `scheme_ptr` points to a GUID that the function allocated with `LocalAlloc()`, which
    // is copied and then freed exactly once.
    let scheme: GUID = unsafe {
        let scheme: GUID = *scheme_ptr;
        LocalFree(Some(HLOCAL(scheme_ptr.cast::<c_void>())));
        scheme
    };

    let mut power_status: Power::SYSTEM_POWER_STATUS = Power::SYSTEM_POWER_STATUS::default();
    // SAFETY: `power_status` is a valid out pointer.
    unsafe { Power::GetSystemPowerStatus(&raw mut power_status) }
        .map_err(|error| format!("GetSystemPowerStatus() failed: {error}"))?;
    // Plans have separate settings for AC and battery (DC) power.
    let on_battery: bool = match power_status.ACLineStatus {
        AC_LINE_OFFLINE => true,
        AC_LINE_ONLINE => false,
        _ => return Err("the power source is unknown".to_string()),
    };

    let guids: [GUID; 3] = [
        scheme,
        SystemServices::GUID_PROCESSOR_SETTINGS_SUBGROUP,
        SystemServices::GUID_PROCESSOR_THROTTLE_MINIMUM,
    ];
    let [scheme, subgroup, setting]: [Option<*const GUID>; 3] =
        guids.each_ref().map(|guid| Some(ptr::from_ref(guid)));
    let mut state: u32 = 0;
    // SAFETY: the GUID pointers refer to `guids`, and `state` is a valid out pointer.
    let error: WIN32_ERROR = unsafe {
        if on_battery {
            WIN32_ERROR(Power::PowerReadDCValueIndex(
                None,
                scheme,
                subgroup,
                setting,
                &raw mut state,
            ))
        } else {
            Power::PowerReadACValueIndex(None, scheme, subgroup, setting, &raw mut state)
        }
    };
    error
        .ok()
        .map_err(|error| format!("cannot read the minimum processor state: {error}"))?;
    Ok(state)
}

/// Reads the finest and the current resolution of the system timer, in 100-nanosecond units.
fn probe_timer_resolution() -> Result<(u32, u32), String> {
    let (mut coarsest, mut finest, mut current): (u32, u32, u32) = (0, 0, 0);
    // SAFETY: the arguments are valid out pointers.
    let status: NTSTATUS =
        unsafe { NtQueryTimerResolution(&raw mut coarsest, &raw mut finest, &raw mut current) };
    if !status.is_ok() {
        return Err(format!("NtQueryTimerResolution() failed with status {:#x}", status.0));
    }
    Ok((finest, current))
}

/// Reads the CPUs on which nanvix-bench may run.
fn probe_affinity() -> Result<CpuAffinity, String> {
    single_processor_group()?;
    let (mut process_mask, mut system_mask): (usize, usize) = (0, 0);
    // SAFETY: `GetCurrentProcess()` returns a pseudo handle, and the masks are valid out pointers.
    unsafe {
        Threading::GetProcessAffinityMask(
            Threading::GetCurrentProcess(),
            &raw mut process_mask,
            &raw mut system_mask,
        )
    }
    .map_err(|error| format!("GetProcessAffinityMask() failed: {error}"))?;
    Ok(CpuAffinity {
        allowed: (0..usize::BITS as usize)
            .filter(|cpu| process_mask & (1 << cpu) != 0)
            .collect(),
        online: system_mask.count_ones() as usize,
        isolated: Vec::new(),
    })
}

/// Reads the busy and the total CPU time of the host, in 100-nanosecond units.
fn read_cpu_times() -> Result<(u64, u64), String> {
    single_processor_group()?;
    let (mut idle, mut kernel, mut user): (FILETIME, FILETIME, FILETIME) = Default::default();
    // SAFETY: the arguments are valid out pointers.
    unsafe {
        Threading::GetSystemTimes(Some(&raw mut idle), Some(&raw mut kernel), Some(&raw mut user))
    }
    .map_err(|error| format!("GetSystemTimes() failed: {error}"))?;
    let to_u64 =
        |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    // Kernel time includes idle time.
    let total: u64 = to_u64(kernel) + to_u64(user);
    Ok((total.saturating_sub(to_u64(idle)), total))
}

/// Fails on hosts with several processor groups (more than 64 CPUs), on which the affinity masks
/// and the CPU times cover only the processor group of the calling thread.
fn single_processor_group() -> Result<(), String> {
    // SAFETY: the function has no preconditions.
    if unsafe { Threading::GetActiveProcessorGroupCount() } > 1 {
        return Err("the host has several processor groups".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
