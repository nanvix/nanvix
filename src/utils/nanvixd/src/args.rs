// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Command-line argument parsing for Nanvix Daemon.
//!
//! This module provides functionality to parse and validate command-line arguments passed to
//! the Nanvix Daemon. It handles various configuration options including network settings,
//! directory paths and guest execution settings, which may also be loaded from a configuration
//! file (see [`Args::OPT_CONFIG_FILE`]).

//==================================================================================================
// Imports
//==================================================================================================

use crate::config::{
    self,
    ConfigFile,
};
use ::anyhow::Result;
use ::nanvix::{
    log::DEFAULT_LOG_DIRECTORY,
    sandbox_config::{
        DeniedPath,
        HostFilter,
        HostIngress,
        HostMount,
        HostRule,
        MountAccess,
        NetworkingMode,
    },
};
use ::std::path::{
    Path,
    PathBuf,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Stores parsed command-line arguments for nanvixd.
///
/// This structure holds all configuration parameters provided via command-line arguments and the
/// configuration file, including network settings, directory paths, hardware topology
/// information, socket types, and workload execution flags.
///
#[derive(Debug, Clone)]
pub struct Args {
    /// Optional path of the configuration file from which options were loaded.
    config_path: Option<String>,
    /// Optional HTTP server socket address (host:port). If present, enables HTTP mode.
    http_sockaddr: Option<String>,
    /// Directory path containing Nanvix binaries.
    binary_directory: String,
    /// Optional file path for redirecting console output.
    console_file: Option<String>,
    /// Optional RAM filesystem image exposed to the guest.
    ramfs_filename: Option<String>,
    /// Directory path for writing log files when log_to_file is enabled.
    log_directory: String,
    /// Program name for interactive mode (first word after `--` separator).
    program_name: Option<String>,
    /// Program arguments for interactive mode (remaining words after `--` separator).
    program_args: Vec<String>,
    /// Optional snapshot path: when set, restore from snapshot instead of cold-booting.
    snapshot_path: Option<String>,
    /// Host directories that the guest sees at distinct directories of `/mnt`.
    host_mounts: Vec<HostMount>,
    /// Guest paths in or above the host mounts that the guest may not access.
    denied_paths: Vec<DeniedPath>,
    /// Optional kernel arguments written to guest control registers.
    kernel_args: Option<String>,
    /// Optional GDB server port: when set, the uservm starts a GDB RSP server on this TCP port.
    #[cfg(feature = "gdb")]
    gdb_port: Option<u16>,
    /// Networking mode.
    networking_mode: NetworkingMode,
    /// Host egress filter built from the `-allow-host` / `-block-host` rules.
    /// Every rule is validated at parse time, so this is always the complete
    /// policy the user asked for.
    host_filter: HostFilter,
    /// Host ingress policy (`-allow-ingress`), which decides which guest
    /// endpoints the host reaches.
    host_ingress: HostIngress,
    /// When `true`, route nanvixd's logs to stdout instead of a auto-named file.
    log_to_stdout: bool,
    /// Optional path of the standalone gateway endpoint -- the host-side
    /// rendezvous point where a consumer reads the guest's stdout/stderr
    /// and writes to its stdin. UDS path on Unix, named pipe path on
    /// Windows. Defaults to a per-process auto path when omitted.
    gateway_sockaddr: Option<String>,
    /// Optional CPU mask to which nanvixd pins itself, from the `nanvixd_core_str` entry of the
    /// hardware locality file of the configuration file.
    cpu_mask: Option<String>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Args {
    /// Command-line flag that prints usage information.
    pub const OPT_HELP: &'static str = "-help";
    /// Command-line option that loads options from a configuration file.
    pub const OPT_CONFIG_FILE: &'static str = "-config";
    /// Command-line option that sets the HTTP socket address.
    pub const OPT_HTTP_SOCKADDR: &'static str = "-http-addr";
    /// Command-line option that sets the binary directory path.
    pub const OPT_BIN_DIRECTORY: &'static str = "-bin-dir";
    /// Command-line option that redirects the console output to a file.
    pub const OPT_CONSOLE_FILE: &'static str = "-console-file";
    /// Command-line option that sets the log directory path.
    pub const OPT_LOG_DIRECTORY: &'static str = "-log-dir";
    /// Command-line option that sets the RAM filesystem image filename.
    pub const OPT_RAMFS_FILENAME: &'static str = "-ramfs";
    /// Command-line separator for interactive mode program and arguments.
    pub const OPT_SEPARATOR: &'static str = "--";
    /// Command-line option for snapshot path.
    pub const OPT_SNAPSHOT: &'static str = "-snapshot";
    /// Command-line option for host directory to mount on the guest at `/mnt`, read-write.
    pub const OPT_MOUNT_DIRECTORY: &'static str = "-mount";
    /// Command-line option (repeatable) that mounts a host directory on the guest at `/mnt` or at a
    /// directory beneath it, read-only or read-write.
    pub const OPT_HOST_MOUNT: &'static str = "-host-mount";
    /// Command-line option (repeatable) that denies the guest a path in or above a host mount.
    pub const OPT_HOST_DENY: &'static str = "-host-deny";
    /// Command-line option for kernel arguments.
    pub const OPT_KERNEL_ARGS: &'static str = "-kernel-args";
    /// Command-line option for GDB server port.
    #[cfg(feature = "gdb")]
    pub const OPT_GDB_PORT: &'static str = "-gdb-port";
    /// Command-line flag that enables host networking for the guest.
    pub const OPT_ALLOW_HOST_NETWORKING: &'static str = "-allow-host-networking";
    /// Command-line option (repeatable) adding a host rule to the egress allowlist.
    pub const OPT_ALLOW_HOST: &'static str = "-allow-host";
    /// Command-line option (repeatable) adding a host rule to the egress blocklist.
    pub const OPT_BLOCK_HOST: &'static str = "-block-host";
    /// Command-line flag that permits DNS to every destination under an egress allowlist.
    pub const OPT_ALLOW_DNS: &'static str = "-allow-dns";
    /// Command-line option that selects the guest endpoints that the host can reach.
    pub const OPT_ALLOW_INGRESS: &'static str = "-allow-ingress";
    /// Command-line flag that routes nanvixd's logs to stdout instead of the auto-named file.
    pub const OPT_LOG_TO_STDOUT: &'static str = "-log-to-stdout";
    /// Command-line option for the standalone gateway endpoint (UDS
    /// path on Unix, named pipe path on Windows).
    pub const OPT_GATEWAY_SOCKADDR: &'static str = "-gateway-sockaddr";

    ///
    /// # Description
    ///
    /// Parses command-line arguments into an Args structure.
    ///
    /// This function processes all supported command-line flags and options, validates them,
    /// and enforces mutual exclusivity between HTTP mode and interactive mode.
    ///
    /// Options may also be loaded from a configuration file given with [`Self::OPT_CONFIG_FILE`].
    /// Options given on the command line take precedence over the configuration file, with the
    /// following refinements:
    ///
    /// - The operation mode and the log destination each count as a single option. Selecting
    ///   interactive mode on the command line overrides the `http_addr` key of the configuration
    ///   file, and [`Self::OPT_LOG_DIRECTORY`] or [`Self::OPT_LOG_TO_STDOUT`] override both the
    ///   `log_dir` and `log_to_stdout` keys.
    /// - Host rules accumulate: the rules of the configuration file apply along with the ones
    ///   given on the command line.
    /// - Host mounts accumulate as well, but no two may share a guest directory.
    ///   [`Self::OPT_MOUNT_DIRECTORY`], a shorthand for a read-write host mount at `/mnt`, is a
    ///   single option though: it overrides the `mount` key of the configuration file.
    /// - Flags that the configuration file turns on cannot be turned off on the command line.
    ///
    /// # Parameters
    ///
    /// - `args`: Vector of command-line arguments to parse.
    ///
    /// # Returns
    ///
    /// On success, returns the parsed arguments. On failure, returns an error describing
    /// the parsing issue or validation failure.
    ///
    pub fn parse(args: Vec<String>) -> Result<Self> {
        let mut config_path: Option<String> = None;
        let mut http_sockaddr: Option<String> = None;
        let mut binary_directory: Option<String> = None;
        let mut console_file: Option<String> = None;
        let mut ramfs_filename: Option<String> = None;
        let mut log_directory: String = DEFAULT_LOG_DIRECTORY.to_string();
        let mut log_directory_set: bool = false;
        let mut program_name: Option<String> = None;
        let mut program_args: Vec<String> = Vec::new();
        let mut snapshot_path: Option<String> = None;
        let mut mount_directory: Option<String> = None;
        let mut host_mounts: Vec<HostMount> = Vec::new();
        let mut denied_paths: Vec<DeniedPath> = Vec::new();
        let mut kernel_args: Option<String> = None;
        #[cfg(feature = "gdb")]
        let mut gdb_port: Option<u16> = None;
        let mut networking_mode: NetworkingMode = NetworkingMode::Disabled;
        let mut allow_hosts: Vec<String> = Vec::new();
        let mut block_hosts: Vec<String> = Vec::new();
        let mut allow_dns: bool = false;
        let mut host_ingress: Option<HostIngress> = None;
        let mut log_to_stdout: bool = false;
        let mut gateway_sockaddr: Option<String> = None;

        let mut i: usize = 1;
        while i < args.len() {
            // Check for separator.
            if args[i] == Self::OPT_SEPARATOR {
                i += 1;
                // The first word after separator is the program name.
                if i < args.len() {
                    program_name = Some(args[i].clone());
                    i += 1;
                    // Remaining words are program arguments.
                    while i < args.len() {
                        program_args.push(args[i].clone());
                        i += 1;
                    }
                }
                break;
            }
            match args[i].as_str() {
                Self::OPT_HELP => {
                    Self::usage(args[0].as_str());
                    return Err(anyhow::anyhow!("wrong usage"));
                },
                Self::OPT_CONFIG_FILE => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_CONFIG_FILE
                        ));
                    }
                    config_path = Some(args[i].clone());
                },
                Self::OPT_HTTP_SOCKADDR => {
                    i += 1;
                    http_sockaddr = Some(args[i].clone());
                },
                Self::OPT_BIN_DIRECTORY => {
                    i += 1;
                    binary_directory = Some(args[i].clone());
                },
                Self::OPT_CONSOLE_FILE => {
                    i += 1;
                    console_file = Some(args[i].clone());
                },
                Self::OPT_GATEWAY_SOCKADDR => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_GATEWAY_SOCKADDR
                        ));
                    }
                    gateway_sockaddr = Some(args[i].clone());
                },
                Self::OPT_LOG_DIRECTORY => {
                    i += 1;
                    log_directory = args[i].clone();
                    log_directory_set = true;
                },
                Self::OPT_RAMFS_FILENAME => {
                    i += 1;
                    ramfs_filename = Some(args[i].clone());
                },
                Self::OPT_SNAPSHOT => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_SNAPSHOT));
                    }
                    config::validate_snapshot_path(&args[i])?;
                    snapshot_path = Some(args[i].clone());
                },
                Self::OPT_MOUNT_DIRECTORY => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_MOUNT_DIRECTORY
                        ));
                    }
                    config::validate_mount_directory(&args[i])?;
                    mount_directory = Some(args[i].clone());
                },
                Self::OPT_HOST_MOUNT => {
                    if i + 3 >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing values for: {} (expected {})",
                            Self::OPT_HOST_MOUNT,
                            HostMount::SYNTAX
                        ));
                    }
                    let mount: HostMount =
                        config::parse_host_mount(&args[i + 1], &args[i + 2], &args[i + 3])
                            .map_err(|error| {
                                anyhow::anyhow!("invalid {} value: {error}", Self::OPT_HOST_MOUNT)
                            })?;
                    host_mounts.push(mount);
                    i += 3;
                },
                Self::OPT_HOST_DENY => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_HOST_DENY));
                    }
                    let path: DeniedPath = DeniedPath::new(&args[i]).map_err(|error| {
                        anyhow::anyhow!("invalid {} value: {error}", Self::OPT_HOST_DENY)
                    })?;
                    denied_paths.push(path);
                },
                Self::OPT_KERNEL_ARGS => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_KERNEL_ARGS
                        ));
                    }
                    kernel_args = Some(args[i].clone());
                },
                // Set GDB server port.
                #[cfg(feature = "gdb")]
                Self::OPT_GDB_PORT => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_GDB_PORT));
                    }
                    gdb_port = Some(args[i].parse::<u16>().map_err(|e| {
                        anyhow::anyhow!("invalid GDB port (arg={}, error={e:?})", args[i])
                    })?);
                },
                Self::OPT_ALLOW_HOST_NETWORKING => {
                    networking_mode = NetworkingMode::Enabled;
                },
                Self::OPT_ALLOW_HOST => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_ALLOW_HOST));
                    }
                    if HostRule::parse(&args[i]).is_none() {
                        return Err(anyhow::anyhow!(
                            "invalid {} value (expected {}): {}",
                            Self::OPT_ALLOW_HOST,
                            HostRule::SYNTAX,
                            args[i]
                        ));
                    }
                    allow_hosts.push(args[i].clone());
                },
                Self::OPT_BLOCK_HOST => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!("missing value for: {}", Self::OPT_BLOCK_HOST));
                    }
                    if HostRule::parse(&args[i]).is_none() {
                        return Err(anyhow::anyhow!(
                            "invalid {} value (expected {}): {}",
                            Self::OPT_BLOCK_HOST,
                            HostRule::SYNTAX,
                            args[i]
                        ));
                    }
                    block_hosts.push(args[i].clone());
                },
                Self::OPT_ALLOW_DNS => {
                    allow_dns = true;
                },
                Self::OPT_ALLOW_INGRESS => {
                    i += 1;
                    if i >= args.len() {
                        Self::usage(args[0].as_str());
                        return Err(anyhow::anyhow!(
                            "missing value for: {}",
                            Self::OPT_ALLOW_INGRESS
                        ));
                    }
                    host_ingress = Some(HostIngress::parse(&args[i]).ok_or_else(|| {
                        anyhow::anyhow!(
                            "invalid {} value (expected {}): {}",
                            Self::OPT_ALLOW_INGRESS,
                            HostIngress::SYNTAX,
                            args[i]
                        )
                    })?);
                },
                Self::OPT_LOG_TO_STDOUT => {
                    log_to_stdout = true;
                },
                arg => {
                    return Err(anyhow::anyhow!("invalid argument: {arg}"));
                },
            }

            i += 1;
        }

        // -log-to-stdout and -log-dir are mutually exclusive: -log-to-stdout routes nanvixd's
        // logs to stdout, making an explicit log directory meaningless.
        if log_to_stdout && log_directory_set {
            anyhow::bail!(
                "{} and {} are mutually exclusive",
                Self::OPT_LOG_TO_STDOUT,
                Self::OPT_LOG_DIRECTORY,
            );
        }

        // Load the configuration file, if any. Options given on the command line take precedence
        // over the ones that it sets.
        let config_file: ConfigFile = match config_path.as_deref() {
            Some(path) => ConfigFile::load(Path::new(path))?,
            None => ConfigFile::default(),
        };

        // The operation mode is a single option: when the command line selects a mode, it
        // overrides the HTTP socket address of the configuration file.
        if http_sockaddr.is_none() && program_name.is_none() {
            http_sockaddr = config_file.http_addr;
        }

        // The log destination is a single option as well: when the command line sets one, it
        // overrides the one of the configuration file.
        if !log_to_stdout && !log_directory_set {
            log_to_stdout = config_file.log_to_stdout;
            if let Some(directory) = config_file.log_dir {
                log_directory = directory;
            }
        }

        let binary_directory: Option<String> = binary_directory.or(config_file.bin_dir);
        let console_file: Option<String> = console_file.or(config_file.console_file);
        let ramfs_filename: Option<String> = ramfs_filename.or(config_file.ramfs);
        let snapshot_path: Option<String> = snapshot_path.or(config_file.snapshot);
        let mount_directory: Option<String> = mount_directory.or(config_file.mount);
        let kernel_args: Option<String> = kernel_args.or(config_file.kernel_args);
        #[cfg(feature = "gdb")]
        let gdb_port: Option<u16> = gdb_port.or(config_file.gdb_port);
        let gateway_sockaddr: Option<String> = gateway_sockaddr.or(config_file.gateway_sockaddr);
        let cpu_mask: Option<String> = config_file.cpu_mask;
        if config_file.allow_host_networking {
            networking_mode = NetworkingMode::Enabled;
        }

        // A host filter is meaningless without host networking enabled -- the
        // guest has no egress to filter. Reject rather than silently ignore.
        if !networking_mode.is_enabled() {
            if !allow_hosts.is_empty() || !block_hosts.is_empty() || allow_dns {
                anyhow::bail!(
                    "{} / {} / {} require {}",
                    Self::OPT_ALLOW_HOST,
                    Self::OPT_BLOCK_HOST,
                    Self::OPT_ALLOW_DNS,
                    Self::OPT_ALLOW_HOST_NETWORKING,
                );
            }
            if !config_file.allow_hosts.is_empty()
                || !config_file.block_hosts.is_empty()
                || config_file.allow_dns
            {
                anyhow::bail!(
                    "allow_hosts / block_hosts / allow_dns of the configuration file require \
                     allow_host_networking or {}",
                    Self::OPT_ALLOW_HOST_NETWORKING,
                );
            }
            // So is an ingress policy: the guest has no endpoint to expose.
            if host_ingress.is_some() {
                anyhow::bail!(
                    "{} requires {}",
                    Self::OPT_ALLOW_INGRESS,
                    Self::OPT_ALLOW_HOST_NETWORKING
                );
            }
            if config_file.allow_ingress.is_some() {
                anyhow::bail!(
                    "allow_ingress of the configuration file requires allow_host_networking or {}",
                    Self::OPT_ALLOW_HOST_NETWORKING,
                );
            }
        }

        // The ingress policy is a single option: the one given on the command line overrides the
        // one of the configuration file, which was validated when it was loaded. Without either,
        // the guest exposes no endpoint.
        let host_ingress: HostIngress = host_ingress
            .or_else(|| {
                config_file
                    .allow_ingress
                    .as_deref()
                    .and_then(HostIngress::parse)
            })
            .unwrap_or_default();

        // Host rules accumulate, like repeated command-line options: the rules of the
        // configuration file apply along with the ones given on the command line.
        let allow_hosts: Vec<String> = config_file
            .allow_hosts
            .into_iter()
            .chain(allow_hosts)
            .collect();
        let block_hosts: Vec<String> = config_file
            .block_hosts
            .into_iter()
            .chain(block_hosts)
            .collect();

        // Host mounts accumulate as well, after the one of `-mount` or `mount`, which is a single
        // option. No two may share a guest directory, whose names compare as hostfsd compares
        // them: without case on Windows.
        let config_host_mounts: Vec<HostMount> = config_file
            .host_mounts
            .iter()
            .map(config::HostMountEntry::to_host_mount)
            .collect::<Result<_>>()?;
        let host_mounts: Vec<HostMount> = mount_directory
            .map(|directory| {
                HostMount::at_mount_point(MountAccess::ReadWrite, PathBuf::from(directory))
            })
            .into_iter()
            .chain(config_host_mounts)
            .chain(host_mounts)
            .collect();
        if let Some(mount) = host_mounts.iter().enumerate().find_map(|(index, mount)| {
            host_mounts[..index]
                .iter()
                .any(|earlier| earlier.shares_guest_directory(mount))
                .then_some(mount)
        }) {
            anyhow::bail!("host mounts share the guest directory {}", mount.guest_directory());
        }

        // Each denied path must lie in or above a host mount, which gives it a type in its listing.
        for path in &denied_paths {
            path.check(&host_mounts)?;
        }

        // Build the policy only after every rule has been validated above. Any
        // allow rule (`-allow-host` or `allow_hosts`) selects deny-by-default,
        // otherwise the default is allow; block rules (`-block-host` or
        // `block_hosts`) always deny and override allow rules, regardless of the
        // order in which they were given. With allow rules, DNS is denied like
        // any other destination unless `-allow-dns` or `allow_dns` enables the
        // DNS exception, which never overrides a block rule.
        let allow_dns: bool = allow_dns || config_file.allow_dns;
        let host_filter: HostFilter =
            HostFilter::from_lists(&allow_hosts, &block_hosts, allow_dns)?;

        // Determine operation mode: HTTP mode is active if -http-addr is provided,
        // interactive mode is active if `--` separator with program name is provided.
        let http_mode: bool = http_sockaddr.is_some();
        let interactive_mode: bool = program_name.is_some();

        // Ensure exactly one mode is active.
        if http_mode && interactive_mode {
            anyhow::bail!(
                "cannot use both HTTP mode ({}) and interactive mode ({}) simultaneously",
                Self::OPT_HTTP_SOCKADDR,
                Self::OPT_SEPARATOR
            );
        }

        if !http_mode && !interactive_mode {
            anyhow::bail!(
                "must specify either HTTP mode ({} <sockaddr>, or http_addr in the configuration \
                 file) or interactive mode ({} <program> [<args>...])",
                Self::OPT_HTTP_SOCKADDR,
                Self::OPT_SEPARATOR
            );
        }

        // Unless overridden, use the directory that contains this executable, so that Nanvix
        // binaries shipped alongside it are picked up regardless of the working directory.
        let binary_directory: String =
            binary_directory.unwrap_or_else(config::default_binary_directory);

        Ok(Self {
            config_path,
            http_sockaddr,
            binary_directory,
            console_file,
            ramfs_filename,
            log_directory,
            program_name,
            program_args,
            snapshot_path,
            host_mounts,
            denied_paths,
            kernel_args,
            #[cfg(feature = "gdb")]
            gdb_port,
            networking_mode,
            host_filter,
            host_ingress,
            log_to_stdout,
            gateway_sockaddr,
            cpu_mask,
        })
    }

    ///
    /// # Description
    ///
    /// Prints program usage information to stdout.
    ///
    /// # Parameters
    ///
    /// - `program_name`: Name of the program executable.
    ///
    pub fn usage(program_name: &str) {
        let http_usage: String = format!(
            "\nUsage (HTTP mode):\n  {program_name} {} <sockaddr> [OPTIONS]\n",
            Self::OPT_HTTP_SOCKADDR,
        );

        println!(
            "\
Nanvix Daemon - System-level service and VM orchestration daemon for Nanvix OS.
{http_usage}
Usage (Interactive mode):
  {program_name} [OPTIONS] {separator} <program> [<args>...]

Options:
  {config} <file>                           Load options from a TOML configuration file. Options \
             given on the command line take precedence.
  {console_file} <file>                     Redirect console output to a file.
  {ramfs_filename} <file>                   Attach a RAM filesystem image to spawned user VMs.
  {bin_dir} <bin_dir>                       Directory containing Nanvix binaries (Default: \
             directory containing this executable).
  {log_dir} <log_dir>                       Directory for log files (Default: \
             {DEFAULT_LOG_DIRECTORY}).
  {snapshot} <path>                         Restore VM from snapshot instead of cold-booting .
  {mount} <host-dir>                        Mount a host directory on the guest at /mnt, \
             read-write (shorthand for {host_mount} rw <host-dir> /mnt).
  {host_mount} <rw|ro> <host-dir> <guest-dir> (Repeatable) Mount a host directory on the guest at \
             <guest-dir>, which is /mnt or a directory beneath it, read-only (ro) or read-write \
             (rw). The directories between /mnt and <guest-dir> that no other host mount provides \
             are read-only and list only the mounts beneath them.
  {host_deny} <guest-path>                  (Repeatable) Deny the guest <guest-path>, which lies \
             in or above a host mount: the listing of its directory shows it, but accessing it, \
             or a path beneath it, fails with EACCES, except in the host mounts beneath it.
  {kernel_args} <args>                      Pass kernel arguments to guest control registers .
  {allow_host_networking}                   Enable host networking for the guest (disabled when \
             omitted).
    {allow_host} <rule>                       (Repeatable) Permit egress that matches this host \
             rule (requires {allow_host_networking}). When given, all other egress is denied, DNS \
             included unless {allow_dns} is given.
    {block_host} <rule>                       (Repeatable) Deny egress that matches this host rule \
             (requires {allow_host_networking}). Always overrides {allow_host} and {allow_dns}. \
             Without {allow_host}, all other egress is permitted.
    {allow_dns}                               With {allow_host}, also permit DNS (port 53 over TCP \
             and UDP) to every destination (requires {allow_host_networking}).
      A host rule has the form {host_rule}, with an IPv6 address or block in brackets. Without a \
             transport and a port, it covers every port over every transport. For example, \
             tcp:127.0.0.1:8080 permits TCP port 8080 only, and tcp:[::1]:8080 that port of the \
             IPv6 loopback address. An IPv4-mapped IPv6 destination (::ffff:a.b.c.d) matches the \
             rules for its IPv4 address. The target host covers 127.0.0.0/8, ::1, and the unicast \
             IPv4 and IPv6 addresses of the host's interfaces (on Windows, not anycast ones): \
             block a service of the host with a rule such as tcp:host:8080, since a rule for one \
             of these addresses does not cover others.
    {allow_ingress} <{ingress_modes}>       Guest endpoints that the host can reach (requires \
             {allow_host_networking}): none (deny, the default), the TCP listeners and UDP \
             sockets bound to a loopback address (loopback), or every one, wildcard, LAN, and \
             Unix ones included (any).
  {log_to_stdout}                          Route nanvixd's own logrus output to stdout instead of \
             a file in {log_dir} (file logger is otherwise the default).
    {gateway_sockaddr} <path>                 Path at which to expose the gateway endpoint -- the \
             host-side rendezvous point where a consumer (e.g. the containerd shim) reads the \
             guest's stdout/stderr and writes to its stdin. UDS path on Unix, named pipe path on \
             Windows. Defaults to a per-process auto path when omitted.{gdb_port_line}
",
            http_usage = http_usage,
            program_name = program_name,
            separator = Self::OPT_SEPARATOR,
            config = Self::OPT_CONFIG_FILE,
            console_file = Self::OPT_CONSOLE_FILE,
            ramfs_filename = Self::OPT_RAMFS_FILENAME,
            bin_dir = Self::OPT_BIN_DIRECTORY,
            log_dir = Self::OPT_LOG_DIRECTORY,
            snapshot = Self::OPT_SNAPSHOT,
            mount = Self::OPT_MOUNT_DIRECTORY,
            host_mount = Self::OPT_HOST_MOUNT,
            host_deny = Self::OPT_HOST_DENY,
            kernel_args = Self::OPT_KERNEL_ARGS,
            allow_host_networking = Self::OPT_ALLOW_HOST_NETWORKING,
            allow_host = Self::OPT_ALLOW_HOST,
            block_host = Self::OPT_BLOCK_HOST,
            allow_dns = Self::OPT_ALLOW_DNS,
            allow_ingress = Self::OPT_ALLOW_INGRESS,
            ingress_modes = HostIngress::SYNTAX,
            host_rule = HostRule::SYNTAX,
            log_to_stdout = Self::OPT_LOG_TO_STDOUT,
            gateway_sockaddr = Self::OPT_GATEWAY_SOCKADDR,
            gdb_port_line = if cfg!(feature = "gdb") {
                "\n  -gdb-port <port>                         GDB server port."
            } else {
                ""
            },
        );
    }

    ///
    /// # Description
    ///
    /// Returns the path of the configuration file from which options were loaded.
    ///
    /// # Returns
    ///
    /// The path given with [`Self::OPT_CONFIG_FILE`], if any.
    ///
    pub fn config_path(&self) -> Option<&str> {
        self.config_path.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the HTTP socket address if HTTP mode is enabled.
    ///
    /// # Returns
    ///
    /// The HTTP socket address if present; `None` otherwise.
    ///
    pub fn http_sockaddr(&self) -> Option<&str> {
        self.http_sockaddr.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the binary directory path.
    ///
    /// This is the directory given with [`Self::OPT_BIN_DIRECTORY`], if any. Otherwise, it is the
    /// directory that contains the running executable (see
    /// [`config::default_binary_directory()`]).
    ///
    /// # Returns
    ///
    /// The binary directory path.
    ///
    pub fn binary_directory(&self) -> &str {
        &self.binary_directory
    }

    ///
    /// # Description
    ///
    /// Returns the console file path.
    ///
    /// # Returns
    ///
    /// The console file path.
    ///
    pub fn console_file(&self) -> Option<String> {
        self.console_file.clone()
    }

    /// Returns the optional standalone gateway endpoint path (UDS on
    /// Unix, named pipe on Windows). See [`Self::OPT_GATEWAY_SOCKADDR`].
    pub fn gateway_sockaddr(&self) -> Option<&str> {
        self.gateway_sockaddr.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the optional RAM filesystem filename.
    ///
    /// # Returns
    ///
    /// The RAM filesystem filename, if present.
    ///
    pub fn ramfs_filename(&self) -> Option<&str> {
        self.ramfs_filename.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the optional snapshot path.
    ///
    /// # Returns
    ///
    /// The snapshot path, if present.
    ///
    pub fn snapshot_path(&self) -> Option<&str> {
        self.snapshot_path.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the host directories that the guest sees at distinct directories of `/mnt`: the one
    /// of [`Self::OPT_MOUNT_DIRECTORY`] or of the `mount` key, if any, then those of the
    /// configuration file, and then those of [`Self::OPT_HOST_MOUNT`].
    ///
    /// # Returns
    ///
    /// The host mounts.
    ///
    pub fn host_mounts(&self) -> &[HostMount] {
        &self.host_mounts
    }

    ///
    /// # Description
    ///
    /// Returns the guest paths in or above the host mounts that the guest may not access, which
    /// [`Self::OPT_HOST_DENY`] sets.
    ///
    /// # Returns
    ///
    /// The denied paths.
    ///
    pub fn denied_paths(&self) -> &[DeniedPath] {
        &self.denied_paths
    }

    ///
    /// # Description
    ///
    /// Returns the optional kernel arguments string.
    ///
    /// # Returns
    ///
    /// The kernel arguments string, if present.
    ///
    pub fn kernel_args(&self) -> Option<&str> {
        self.kernel_args.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the log directory.
    ///
    /// # Returns
    ///
    /// The log directory.
    ///
    pub fn log_directory(&self) -> &str {
        &self.log_directory
    }

    ///
    /// # Description
    ///
    /// Indicates whether interactive mode is enabled.
    ///
    /// # Returns
    ///
    /// `true` if interactive mode is enabled; `false` otherwise.
    ///
    pub fn interactive_mode(&self) -> bool {
        self.program_name.is_some()
    }

    ///
    /// # Description
    ///
    /// Returns the program name for interactive mode.
    ///
    /// # Returns
    ///
    /// The program name if specified; `None` otherwise.
    ///
    pub fn program_name(&self) -> Option<&str> {
        self.program_name.as_deref()
    }

    ///
    /// # Description
    ///
    /// Returns the program arguments for interactive mode.
    ///
    /// # Returns
    ///
    /// A reference to the vector of program arguments.
    ///
    pub fn program_args(&self) -> &[String] {
        &self.program_args
    }

    ///
    /// # Description
    ///
    /// Returns the GDB server port.
    ///
    /// # Returns
    ///
    /// The GDB server port, if specified.
    ///
    #[cfg(feature = "gdb")]
    pub fn gdb_port(&self) -> Option<u16> {
        self.gdb_port
    }

    /// Returns the networking mode.
    pub fn networking_mode(&self) -> NetworkingMode {
        self.networking_mode
    }

    /// Returns the host egress filter built from the `-allow-host` /
    /// `-block-host` rules. Returns [`HostFilter::allow_all`] when neither is set.
    pub fn host_filter(&self) -> HostFilter {
        self.host_filter.clone()
    }

    /// Returns the host ingress policy (`-allow-ingress`), which is
    /// [`HostIngress::Deny`] when none is given.
    pub fn host_ingress(&self) -> HostIngress {
        self.host_ingress
    }

    /// When `true`, nanvixd should route its logrus output to stdout
    /// instead of the file logger. See [`Self::OPT_LOG_TO_STDOUT`].
    pub fn log_to_stdout(&self) -> bool {
        self.log_to_stdout
    }

    ///
    /// # Description
    ///
    /// Returns the CPU mask to which nanvixd pins itself.
    ///
    /// The CPU mask is the `nanvixd_core_str` entry of the hardware locality file that the `hwloc`
    /// key of the configuration file names. It has been validated already.
    ///
    /// # Returns
    ///
    /// The CPU mask, if any.
    ///
    pub fn cpu_mask(&self) -> Option<&str> {
        self.cpu_mask.as_deref()
    }
}

//==================================================================================================
// Unit tests
//==================================================================================================

#[cfg(test)]
mod tests;
