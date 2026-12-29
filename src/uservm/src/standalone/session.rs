// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host side of the session-control protocol of a standalone User VM (see
//! [`::syscall::session`]): the I/O handler relays the events of the exec supervisor of the guest,
//! and a [`StandaloneVmSession`] sends it commands.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    counters::MessageCounters,
    host_io::HostIo,
};
use ::anyhow::Result;
use ::log::warn;
use ::std::sync::{
    Arc,
    Mutex,
    PoisonError,
};
use ::sys::{
    ipc::{
        IkcFrame,
        Message,
        MessageReceiver,
        MessageSender,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::syscall::{
    SystemCallMessage,
    session::{
        SessionCommand,
        SessionEvent,
        SessionExecRequest,
        SessionOperationId,
    },
};
use ::tokio::sync::mpsc;

//==================================================================================================
// Constants
//==================================================================================================

/// Number of events that may wait for the host, which reads the few events of each command.
const SESSION_EVENT_CAPACITY: usize = 64;

//==================================================================================================
// Structures
//==================================================================================================

/// Thread of the exec supervisor that takes commands, once it reported `READY`.
type ControlThread = Arc<Mutex<Option<ThreadIdentifier>>>;

/// Guest side of the session of a VM, which the I/O handler holds.
pub(super) struct SessionRelay {
    /// Thread of the exec supervisor that takes commands.
    control: ControlThread,
    /// Sends the events of the exec supervisor to the host.
    events_tx: mpsc::Sender<SessionEvent>,
}

/// Host side of the session of a standalone VM, which runs programs, one at a time, through the
/// exec supervisor of the guest, the init process of a session image.
///
/// The commands fail until the supervisor reports [`SessionEvent::Ready`], and once the guest no
/// longer runs. Each [`SessionExecRequest`] then gets [`SessionEvent::Busy`], or
/// [`SessionEvent::Exited`] or [`SessionEvent::Failed`], after [`SessionEvent::Started`] if the
/// process of its program started.
pub struct StandaloneVmSession {
    /// Sends IKC frames to the guest, without keeping its input channel open.
    vm_input: mpsc::WeakSender<IkcFrame>,
    /// Counts the frames sent to the guest, as the memory thread checks that it gets no others.
    counters: MessageCounters,
    /// Thread of the exec supervisor that takes commands.
    control: ControlThread,
    /// Receives the events of the exec supervisor.
    events_rx: mpsc::Receiver<SessionEvent>,
    /// Keeps the parts of a request together, as the supervisor reassembles them in order.
    send_lock: ::tokio::sync::Mutex<()>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SessionRelay {
    /// Relays the event that a message of the guest reports to the host, if the init process sent
    /// it. The thread that reports `READY`, which the guest kernel stamps as the sender of the
    /// message, takes the commands of the host from then on, which `host_io` records for snapshots.
    pub(super) fn relay(&self, source: MessageSender, msg: &SystemCallMessage, host_io: &HostIo) {
        if source.pid != ProcessIdentifier::INIT {
            warn!("standalone io_handler: rejecting session event from {:?}", source.pid);
            return;
        }
        let event: SessionEvent = match SessionEvent::decode(msg) {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err(error) => {
                warn!("standalone io_handler: dropping session event (error={error:?})");
                return;
            },
        };
        if event == SessionEvent::Ready {
            *self.control.lock().unwrap_or_else(PoisonError::into_inner) = Some(source.tid);
            host_io.open_session();
        }
        if let Err(error) = self.events_tx.try_send(event) {
            warn!("standalone io_handler: dropping session event (error={error})");
        }
    }
}

impl StandaloneVmSession {
    /// Creates the side of the session that the I/O handler holds, and the one of the host, which
    /// sends IKC frames to the guest through `vm_input`, and counts them in `counters`.
    pub(super) fn channel(
        vm_input: mpsc::WeakSender<IkcFrame>,
        counters: MessageCounters,
    ) -> (SessionRelay, Self) {
        let control: ControlThread = Arc::new(Mutex::new(None));
        let (events_tx, events_rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        let relay: SessionRelay = SessionRelay {
            control: control.clone(),
            events_tx,
        };
        let session: Self = Self {
            vm_input,
            counters,
            control,
            events_rx,
            send_lock: ::tokio::sync::Mutex::new(()),
        };
        (relay, session)
    }

    /// Waits for the next event of the exec supervisor, which is `None` once the I/O handler of the
    /// VM stopped.
    pub async fn next_event(&mut self) -> Option<SessionEvent> {
        self.events_rx.recv().await
    }

    /// Asks the exec supervisor to run a program. [`SessionExecRequest::new`] checked the limits
    /// of the request, which the supervisor checks again.
    pub async fn exec(&self, request: &SessionExecRequest) -> Result<()> {
        let messages: Vec<Message> = request
            .into_messages(self.receiver()?)
            .map_err(|error| ::anyhow::anyhow!("failed to split exec request: {error:?}"))?;
        self.send(messages).await
    }

    /// Asks the exec supervisor to send `signal` to the process group of the program of `EXEC`
    /// request `op`, which it ignores if that program no longer runs.
    pub async fn cancel(&self, op: SessionOperationId, signal: u32) -> Result<()> {
        let command: SessionCommand = SessionCommand::Cancel { op, signal };
        self.send(vec![command.into_message(self.receiver()?)])
            .await
    }

    /// Asks the exec supervisor to stop the program that runs, if any, and to power the guest off.
    pub async fn shutdown(&self) -> Result<()> {
        self.send(vec![SessionCommand::Shutdown.into_message(self.receiver()?)])
            .await
    }

    /// Returns the receiver of the commands of the host, once the supervisor reported `READY`.
    fn receiver(&self) -> Result<MessageReceiver> {
        match *self.control.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(tid) => Ok(MessageReceiver::new(ProcessIdentifier::INIT, tid)),
            None => Err(::anyhow::anyhow!("the exec supervisor did not report READY")),
        }
    }

    /// Sends messages to the guest, in order.
    async fn send(&self, messages: Vec<Message>) -> Result<()> {
        let _guard: ::tokio::sync::MutexGuard<'_, ()> = self.send_lock.lock().await;
        let vm_input: mpsc::Sender<IkcFrame> = self
            .vm_input
            .upgrade()
            .ok_or_else(|| ::anyhow::anyhow!("the guest no longer runs"))?;
        for message in messages {
            self.counters.increment_io_handler_messages_sent();
            vm_input
                .send(IkcFrame::Message(message))
                .await
                .map_err(|_| ::anyhow::anyhow!("the guest no longer runs"))?;
        }
        Ok(())
    }
}
