// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! HTTP server implementation for Nanvix Daemon.
//!
//! This module provides the HTTP server that listens for incoming client connections and
//! dispatches requests to appropriate handlers. It manages the server lifecycle, handles
//! graceful shutdown on shutdown signals, and maintains the sandbox cache for all active
//! instances.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    client::HttpClient,
    signal::ShutdownSignal,
    StandaloneState,
};
use ::anyhow::Result;
use ::hyper::server::conn::http1;
use ::hyper_util::rt::TokioIo;
use ::log::{
    debug,
    error,
    info,
};
use ::nanvix_sandbox_config::StandaloneConfig;
use ::std::{
    future::Future,
    net::SocketAddr,
    sync::Arc,
};
use ::tokio::{
    net::{
        TcpListener,
        TcpStream,
    },
    task::JoinSet,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// HTTP server for the Nanvix Daemon.
///
/// This structure manages the HTTP server that listens for incoming client connections,
/// handles shutdown signals for graceful shutdown, and maintains the sandbox cache for
/// all active instances. It provides the main event loop for the daemon.
///
pub struct HttpServer {
    /// Socket address to bind the HTTP server to.
    sockaddr: String,
    /// Configuration for standalone VM management.
    config: StandaloneConfig,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl HttpServer {
    ///
    /// # Description
    ///
    /// Creates a new HTTP server with the specified standalone configuration.
    ///
    /// # Parameters
    ///
    /// - `sockaddr`: Socket address (host:port) to bind the server to.
    /// - `config`: Standalone configuration with kernel and VM parameters.
    ///
    /// # Returns
    ///
    /// A new HTTP server instance ready to be started.
    ///
    pub fn new(sockaddr: &str, config: StandaloneConfig) -> Self {
        Self {
            sockaddr: sockaddr.to_string(),
            config,
        }
    }

    ///
    /// # Description
    ///
    /// Runs the HTTP server's main event loop.
    ///
    /// This method binds to the configured address, accepts incoming connections, and dispatches
    /// them to HTTP client handlers. Connections are served concurrently.
    ///
    /// The server runs until a shutdown signal is received (`SIGINT`, `SIGTERM`, `SIGHUP`, or
    /// `SIGQUIT` on Unix, Ctrl-C on Windows), at which point it performs graceful shutdown by
    /// cleaning up all active sandboxes. The connections that are being served when the shutdown
    /// signal arrives are closed, and their in-flight requests are cancelled.
    ///
    /// # Returns
    ///
    /// On success, returns an empty tuple after graceful shutdown. On failure, returns an error
    /// describing what went wrong during server operation.
    ///
    pub async fn run(&mut self) -> Result<()> {
        // Initialize shared state and install shutdown signal handlers before binding the socket,
        // as some setups may use socket readiness to probe nanvixd's readiness, and they may stop
        // nanvixd right after it becomes ready.
        let state: Arc<StandaloneState> = Arc::new(StandaloneState::new(self.config.clone()));
        let mut shutdown_signal: ShutdownSignal = ShutdownSignal::new()?;
        let http_listener: TcpListener = TcpListener::bind(&self.sockaddr).await?;

        serve(http_listener, state, shutdown_signal.recv()).await;

        Ok(())
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Serves incoming connections until a shutdown signal is received, and then performs graceful
/// shutdown by cleaning up all active sandboxes.
///
/// Each connection is served by a task of its own, so that a request that takes arbitrarily long
/// does not hold up the others: a client may keep an idle connection alive, and a WAIT request
/// waits for the VM to exit, which it may never do on its own. Once the shutdown signal arrives, the
/// connections that are being served are closed, and their in-flight requests are cancelled.
///
/// # Parameters
///
/// - `http_listener`: Listener that accepts client connections.
/// - `state`: Shared standalone state.
/// - `shutdown_signal`: Future that completes with the name of the shutdown signal once it is
///   received.
///
async fn serve(
    http_listener: TcpListener,
    state: Arc<StandaloneState>,
    shutdown_signal: impl Future<Output = &'static str>,
) {
    ::tokio::pin!(shutdown_signal);

    // Tasks serving the connections.
    let mut connections: JoinSet<()> = JoinSet::new();

    let signal: &str = loop {
        tokio::select! {
            result = http_listener.accept() => {
                let (stream, sockaddr): (TcpStream, SocketAddr) = match result {
                    Ok(connection) => connection,
                    Err(e) => {
                        error!("failed to accept connection ({e:?})");
                        continue;
                    },
                };
                debug!("accepted connection from {sockaddr:?}");
                // Disable Nagle's algorithm so small HTTP responses are sent immediately
                // instead of being delayed up to 40 ms by the TCP delayed-ACK interaction.
                if let Err(e) = stream.set_nodelay(true) {
                    error!("failed to set TCP_NODELAY (error={e:?})");
                }
                let client: HttpClient = HttpClient::new(state.clone());
                let io: TokioIo<TcpStream> = TokioIo::new(stream);
                connections.spawn(async move {
                    if let Err(e) = http1::Builder::new().serve_connection(io, client).await {
                        error!("failed to serve connection from {sockaddr:?} (error={e:?})");
                    }
                });
            },
            // Reap the tasks of the connections that were served.
            Some(result) = connections.join_next(), if !connections.is_empty() => {
                if let Err(e) = result {
                    error!("connection task failed (error={e:?})");
                }
            },
            signal = &mut shutdown_signal => break signal,
        }
    };

    info!("received {signal}, stopping...");
    if !connections.is_empty() {
        info!("closing {} connection(s) to shut down", connections.len());
    }
    connections.shutdown().await;
    let has_vm: bool = state.has_running_vm().await;
    info!("shutdown snapshot: has_running_vm={has_vm}");
    state.cleanup().await;
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
pub(crate) mod tests;
