// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod delivery_sequence;
#[cfg(feature = "test")]
mod test;

//==================================================================================================
// Imports
//==================================================================================================

pub(crate) use self::delivery_sequence::DeliverySequence;
#[cfg(feature = "test")]
pub(crate) use self::test::new_test_delivery_sequence;
#[cfg(feature = "test")]
pub(super) use self::test::test;
use crate::{
    mm::{
        try_box,
        try_vec_with_capacity,
    },
    pm::process::{
        LifecycleCreationCredit,
        LifecycleCreationReservation,
        LifecycleTerminationCredit,
        ThreadLifecycleReservation,
        ThreadLifecycleTerminationCredit,
    },
};
use ::alloc::{
    boxed::Box,
    vec::Vec,
};
use ::core::mem;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    event::{
        ProcessCreationInfo,
        ProcessTerminationInfo,
        ThreadTerminationInfo,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};

::static_assert::assert_eq!(mem::size_of::<ProcessTerminationInfo>() <= Message::PAYLOAD_SIZE);
::static_assert::assert_eq!(mem::size_of::<ProcessCreationInfo>() <= Message::PAYLOAD_SIZE);
::static_assert::assert_eq!(mem::size_of::<ThreadTerminationInfo>() <= Message::PAYLOAD_SIZE);

/// Number of process-creation reservations. This is the depth of the undelivered-creation buffer:
/// it bounds how many processes may be created while the lifecycle consumer is stalled, not how many
/// may be live.
const PROCESS_CREATION_RESERVATIONS: usize = ::config::kernel::MAX_PROCESSES;

/// Number of process-termination reservations. This must be at least the maximum number of live
/// processes, because each one holds a credit from creation until its termination record is
/// delivered. The excess over that bound is undelivered-termination buffer depth.
const PROCESS_TERMINATION_RESERVATIONS: usize = ::config::kernel::MAX_PROCESSES;

/// Number of thread-termination reservations. The permanent bootstrap kernel thread cannot
/// terminate and therefore does not consume an undeliverable reservation.
const THREAD_TERMINATION_RESERVATIONS: usize = match ::config::kernel::MAX_THREADS.checked_sub(1) {
    Some(capacity) => capacity,
    None => panic!("thread lifecycle capacity underflow"),
};

/// Number of lifecycle records that may be queued. This covers every credit even though credits
/// retained by live processes and threads do not occupy queue slots.
const LIFECYCLE_CAPACITY: usize = {
    let process_capacity: usize =
        match PROCESS_CREATION_RESERVATIONS.checked_add(PROCESS_TERMINATION_RESERVATIONS) {
            Some(capacity) => capacity,
            None => panic!("process lifecycle capacity overflow"),
        };
    match process_capacity.checked_add(THREAD_TERMINATION_RESERVATIONS) {
        Some(capacity) => capacity,
        None => panic!("thread lifecycle capacity overflow"),
    }
};

//==================================================================================================
// Lifecycle Notification
//==================================================================================================

/// Lifecycle record stored in the ordered delivery broker.
enum LifecycleNotification {
    /// Process-creation record.
    Creation(ProcessCreationInfo, LifecycleCreationCredit),
    /// Process-termination record.
    Termination(ProcessTerminationInfo, LifecycleTerminationCredit),
    /// Thread-termination record.
    ThreadTermination(ThreadTerminationInfo, ThreadLifecycleTerminationCredit),
}

impl LifecycleNotification {
    ///
    /// # Description
    ///
    /// Serializes this lifecycle record into a message addressed to a process.
    ///
    /// # Parameters
    ///
    /// - `owner`: Identifier of the process that owns the lifecycle notification.
    ///
    /// # Returns
    ///
    /// The serialized lifecycle message.
    ///
    fn to_message(&self, owner: ProcessIdentifier) -> Message {
        match self {
            Self::Creation(info, _) => {
                lifecycle_message(MessageType::ProcessCreationEvent, &info.to_ne_bytes(), owner)
            },
            Self::Termination(info, _) => {
                lifecycle_message(MessageType::ProcessTerminationEvent, &info.to_ne_bytes(), owner)
            },
            Self::ThreadTermination(info, _) => {
                lifecycle_message(MessageType::ThreadTerminationEvent, &info.to_ne_bytes(), owner)
            },
        }
    }
}

///
/// # Description
///
/// Builds a lifecycle message that the kernel sends to a process.
///
/// # Parameters
///
/// - `message_type`: Type of the lifecycle message.
/// - `info_bytes`: Serialized lifecycle record, which fits in the payload of a message.
/// - `receiver`: Identifier of the process that receives the message.
///
/// # Returns
///
/// The lifecycle message.
///
fn lifecycle_message(
    message_type: MessageType,
    info_bytes: &[u8],
    receiver: ProcessIdentifier,
) -> Message {
    let mut payload: [u8; Message::PAYLOAD_SIZE] = [0u8; Message::PAYLOAD_SIZE];
    payload[0..info_bytes.len()].copy_from_slice(info_bytes);

    Message {
        source: MessageSender::KERNEL,
        destination: MessageReceiver::new(receiver, ThreadIdentifier::NONE),
        message_type,
        payload,
        ..Message::default()
    }
}

//==================================================================================================
// Lifecycle Reservation Pool
//==================================================================================================

/// Fixed-capacity reservation pool embedded in the delivery broker. Reservations carry no identity
/// because the credit types are linear and constructible only through [`DeliveryBroker`], so a
/// credit can be neither forged nor released twice.
struct LifecycleReservationPool<const CAPACITY: usize> {
    /// Number of reserved slots.
    in_use: usize,
}

impl<const CAPACITY: usize> LifecycleReservationPool<CAPACITY> {
    ///
    /// # Description
    ///
    /// Creates a fully available reservation pool.
    ///
    /// # Returns
    ///
    /// A reservation pool with no reserved slots.
    ///
    const fn new() -> Self {
        Self { in_use: 0 }
    }

    ///
    /// # Description
    ///
    /// Reserves one slot when capacity is available.
    ///
    /// # Returns
    ///
    /// `true` if a slot was reserved, otherwise `false`.
    ///
    fn try_reserve(&mut self) -> bool {
        if self.in_use >= CAPACITY {
            return false;
        }
        self.in_use += 1;
        true
    }

    ///
    /// # Description
    ///
    /// Releases one reserved slot.
    ///
    /// # Panics
    ///
    /// This function panics if no slot is currently reserved.
    ///
    fn release(&mut self) {
        self.in_use = match self.in_use.checked_sub(1) {
            Some(in_use) => in_use,
            None => unreachable!("lifecycle reservation was released twice"),
        };
    }

    ///
    /// # Description
    ///
    /// Releases every reservation.
    ///
    /// # Returns
    ///
    /// The number of reservations that were retained before the release.
    ///
    fn release_all(&mut self) -> usize {
        mem::take(&mut self.in_use)
    }
}

//==================================================================================================
// Lifecycle Queue
//==================================================================================================

/// Lifecycle record and its delivery sequence.
type LifecycleRecord = (DeliverySequence, LifecycleNotification);

/// Number of lifecycle records stored in each independently allocated queue chunk, derived so that
/// a chunk fills the kernel heap's largest slab.
const LIFECYCLE_QUEUE_CHUNK_CAPACITY: usize =
    ::config::kernel::MAX_SLAB_SIZE / mem::size_of::<Option<LifecycleRecord>>();

::static_assert::assert_eq!(LIFECYCLE_QUEUE_CHUNK_CAPACITY >= 1);

/// Number of queue chunks required to hold every lifecycle reservation.
const LIFECYCLE_QUEUE_CHUNKS: usize = LIFECYCLE_CAPACITY.div_ceil(LIFECYCLE_QUEUE_CHUNK_CAPACITY);

/// Slab-sized portion of the preallocated lifecycle queue.
struct LifecycleQueueChunk {
    /// Record slots owned by this chunk.
    records: [Option<LifecycleRecord>; LIFECYCLE_QUEUE_CHUNK_CAPACITY],
}

impl LifecycleQueueChunk {
    ///
    /// # Description
    ///
    /// Creates an empty lifecycle queue chunk.
    ///
    /// # Returns
    ///
    /// A chunk whose record slots are all vacant.
    ///
    fn new() -> Self {
        Self {
            records: [const { None }; LIFECYCLE_QUEUE_CHUNK_CAPACITY],
        }
    }
}

::static_assert::assert_eq!(
    mem::size_of::<LifecycleQueueChunk>() <= ::config::kernel::MAX_SLAB_SIZE
);
::static_assert::assert_eq!(
    LIFECYCLE_QUEUE_CHUNKS * mem::size_of::<Box<LifecycleQueueChunk>>()
        <= ::config::kernel::MAX_SLAB_SIZE
);

/// Fixed-capacity ring whose backing chunks are fully allocated during kernel initialization.
struct LifecycleQueue {
    /// Preallocated queue chunks. Each chunk is boxed separately so every allocation fits the
    /// kernel heap's maximum slab size.
    #[allow(clippy::vec_box)]
    chunks: Vec<Box<LifecycleQueueChunk>>,
    /// Logical index of the oldest record.
    head: usize,
    /// Number of records currently stored.
    len: usize,
}

impl LifecycleQueue {
    ///
    /// # Description
    ///
    /// Fallibly preallocates every chunk of an empty lifecycle queue.
    ///
    /// # Returns
    ///
    /// Upon success, an empty lifecycle queue with all backing chunks allocated. Otherwise, an
    /// error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an error if any queue chunk cannot be allocated.
    ///
    fn new() -> Result<Self, Error> {
        let mut chunks: Vec<Box<LifecycleQueueChunk>> =
            try_vec_with_capacity(LIFECYCLE_QUEUE_CHUNKS)?;
        for _ in 0..LIFECYCLE_QUEUE_CHUNKS {
            chunks.push(try_box(LifecycleQueueChunk::new())?);
        }

        Ok(Self {
            chunks,
            head: 0,
            len: 0,
        })
    }

    ///
    /// # Description
    ///
    /// Reports whether no records are buffered.
    ///
    /// # Returns
    ///
    /// `true` if the queue is empty, otherwise `false`.
    ///
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    ///
    /// # Description
    ///
    /// Returns the slot that backs a ring index.
    ///
    /// # Parameters
    ///
    /// - `index`: Ring index whose backing slot is resolved.
    ///
    /// # Returns
    ///
    /// A shared reference to the backing slot.
    ///
    fn slot(&self, index: usize) -> &Option<LifecycleRecord> {
        &self.chunks[index / LIFECYCLE_QUEUE_CHUNK_CAPACITY].records
            [index % LIFECYCLE_QUEUE_CHUNK_CAPACITY]
    }

    ///
    /// # Description
    ///
    /// Returns the slot that backs a ring index, for mutation.
    ///
    /// # Parameters
    ///
    /// - `index`: Ring index whose backing slot is resolved.
    ///
    /// # Returns
    ///
    /// A mutable reference to the backing slot.
    ///
    fn slot_mut(&mut self, index: usize) -> &mut Option<LifecycleRecord> {
        &mut self.chunks[index / LIFECYCLE_QUEUE_CHUNK_CAPACITY].records
            [index % LIFECYCLE_QUEUE_CHUNK_CAPACITY]
    }

    ///
    /// # Description
    ///
    /// Returns a shared reference to the oldest record.
    ///
    /// # Returns
    ///
    /// The oldest buffered record, or [`None`] if the queue is empty.
    ///
    /// # Panics
    ///
    /// This function panics if the queue is non-empty but its head slot is vacant, which indicates
    /// a broken ring invariant.
    ///
    fn front(&self) -> Option<&LifecycleRecord> {
        if self.is_empty() {
            return None;
        }
        match self.slot(self.head) {
            Some(record) => Some(record),
            None => unreachable!("lifecycle queue head is vacant"),
        }
    }

    ///
    /// # Description
    ///
    /// Appends a record without allocating.
    ///
    /// # Parameters
    ///
    /// - `record`: Record to append at the tail of the queue.
    ///
    /// # Panics
    ///
    /// This function panics if the preallocated queue is full or its tail slot is occupied, which
    /// indicates a broken ring invariant.
    ///
    fn push_back(&mut self, record: LifecycleRecord) {
        if self.len >= LIFECYCLE_CAPACITY {
            unreachable!("preallocated lifecycle queue is full");
        }

        let tail: usize = (self.head + self.len) % LIFECYCLE_CAPACITY;
        let slot: &mut Option<LifecycleRecord> = self.slot_mut(tail);
        if slot.is_some() {
            unreachable!("lifecycle queue tail is occupied");
        }
        *slot = Some(record);
        self.len += 1;
    }

    ///
    /// # Description
    ///
    /// Removes and returns the oldest record.
    ///
    /// # Returns
    ///
    /// The oldest buffered record, or [`None`] if the queue is empty.
    ///
    /// # Panics
    ///
    /// This function panics if the queue is non-empty but its head slot is vacant, which indicates
    /// a broken ring invariant.
    ///
    fn pop_front(&mut self) -> Option<LifecycleRecord> {
        if self.is_empty() {
            return None;
        }

        let head: usize = self.head;
        self.head = (self.head + 1) % LIFECYCLE_CAPACITY;
        self.len -= 1;
        match self.slot_mut(head).take() {
            Some(record) => Some(record),
            None => unreachable!("lifecycle queue head is vacant"),
        }
    }
}

//==================================================================================================
// Thread-Exit Records
//==================================================================================================

/// Copy of a thread-termination record queued for the thread-exit observer.
struct ThreadExitRecord {
    /// Delivery sequence, shared with the original record queued for the lifecycle owner.
    sequence: DeliverySequence,
    /// Thread-termination record.
    info: ThreadTerminationInfo,
    /// Did the lifecycle owner receive the original record? If so, the reservation of the thread
    /// is released when the observer receives this copy.
    owner_received: bool,
}

/// Number of thread-exit records that may be queued. A queued copy retains the thread-termination
/// reservation of its thread until the observer receives it, so these reservations bound the queue.
const THREAD_EXIT_CAPACITY: usize = THREAD_TERMINATION_RESERVATIONS;

/// Fixed-capacity FIFO of thread-exit records. The records are stored inline, because the queue
/// does not fit in one slab of the kernel heap on every target, and committing a record must not
/// allocate.
struct ThreadExitQueue {
    /// Queued records, oldest first, in slots `0..len`.
    records: [Option<ThreadExitRecord>; THREAD_EXIT_CAPACITY],
    /// Number of queued records.
    len: usize,
}

impl ThreadExitQueue {
    /// Creates an empty queue.
    const fn new() -> Self {
        Self {
            records: [const { None }; THREAD_EXIT_CAPACITY],
            len: 0,
        }
    }

    /// Reports whether no record is queued.
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the oldest record, if any.
    fn front(&self) -> Option<&ThreadExitRecord> {
        self.records.first().and_then(Option::as_ref)
    }

    /// Returns the queued record with a given delivery sequence, if any.
    fn find_mut(&mut self, sequence: DeliverySequence) -> Option<&mut ThreadExitRecord> {
        self.records[..self.len]
            .iter_mut()
            .filter_map(Option::as_mut)
            .find(|record| record.sequence == sequence)
    }

    /// Appends a record. Reservations bound the queue, so a full queue is a kernel bug.
    fn push_back(&mut self, record: ThreadExitRecord) {
        match self.records.get_mut(self.len) {
            Some(slot) => *slot = Some(record),
            None => unreachable!("thread-exit queue is full"),
        }
        self.len += 1;
    }

    /// Removes and returns the oldest record, if any. The queue holds at most a few dozen records,
    /// so shifting the others is cheap.
    fn pop_front(&mut self) -> Option<ThreadExitRecord> {
        let record: ThreadExitRecord = self.records.first_mut()?.take()?;
        self.records[..self.len].rotate_left(1);
        self.len -= 1;
        Some(record)
    }
}

//==================================================================================================
// Delivery Broker
//==================================================================================================

/// Accounting for lifecycle state disposed during terminal shutdown.
pub(super) struct LifecycleDisposal {
    /// Queued records discarded without being delivered.
    pub(super) undelivered_records: usize,
    /// Reservations still retained outside queued records.
    pub(super) retained_reservations: usize,
}

///
/// # Description
///
/// Orders the delivery domain shared by local IPC and lifecycle notifications: it reserves
/// lifecycle capacity, allocates the sequence number stamped on every committed item, holds records
/// in production-sequence order, and tracks whether the lifecycle owner needs a deferred wakeup.
///
/// # Ordered Domain
///
/// Every item takes the next [`DeliverySequence`] when it commits to kernel storage: a local IPC
/// message when it is posted to a mailbox, and a lifecycle record when its transition commits. A
/// process creation commits with the new process, a thread termination commits at the first
/// live-to-zombie transition of the thread, and a process termination commits when the final
/// thread transition creates the zombie process. A receiver is served the eligible item with the
/// lowest sequence, whether it is IPC or a lifecycle record, so the owner of the scheduling-event
/// class observes production order: the creation of a process precedes the termination of each of
/// its threads, every thread termination precedes the termination of the process, and a thread
/// termination follows every message that the thread sent before it terminated. Interrupts and
/// exceptions are not part of this domain. Sequences never wrap, and delivery is transactional: a
/// failed copy to user space leaves the selected item queued with its sequence.
///
/// # Creation Backpressure
///
/// Committing a lifecycle record never allocates nor fails, because its capacity is reserved before
/// the creation that will produce it commits: a process reserves its creation and termination
/// records, and every thread, including the main thread of a new process and the replacement thread
/// of `execv()`, reserves its termination record. A creation that fails cancels its reservations. A
/// reservation is released only when the consumer receives the record that holds it, when the
/// record commits without an owner (see below), or at terminal shutdown: joining, reaping, or
/// harvesting a zombie reclaims execution resources but keeps its record and reservation. A
/// stalled consumer therefore makes creation fail with [`ErrorCode::OutOfMemory`] once the
/// reservations are exhausted, without losing any record, and creation resumes as soon as
/// deliveries release reservations. The permanent bootstrap kernel thread never terminates and
/// reserves nothing.
///
/// # Absent Owner
///
/// Only procd claims the scheduling-event class, so once the kernel spawned the boot image without
/// procd, no process will ever receive a lifecycle record. The broker then becomes ownerless: it
/// releases the records queued so far, as if the owner had received them, and every later record
/// releases its reservation as it commits instead of being queued. Creation is then bounded only by
/// the number of live processes and threads.
///
/// # Thread-Exit Observer
///
/// Besides the owner of the scheduling-event class, one process may be bound as the thread-exit
/// observer: the kernel then queues a copy of every thread-termination record for it, under the
/// sequence of the original record. The observer is served its copies with the same ordering rule,
/// so it receives the termination of a thread after every message that the thread sent to it, and
/// can reclaim the requests that the thread left pending. A thread-termination reservation is
/// released only when both the owner and the observer received the record, so a stalled observer
/// backpressures thread creation as a stalled owner does. Without an owner, the observer still
/// receives its copies, and its receipt releases the reservation. The copies of an observer that
/// terminates are discarded.
///
pub(super) struct DeliveryBroker {
    /// Sequence number to allocate to the next committed item.
    next_sequence: Option<DeliverySequence>,
    /// Lifecycle records in production-sequence order.
    lifecycle: LifecycleQueue,
    /// Capacity reserved by pending or queued process-creation records.
    creation_reservations: LifecycleReservationPool<PROCESS_CREATION_RESERVATIONS>,
    /// Capacity reserved by live processes or queued process-termination records.
    termination_reservations: LifecycleReservationPool<PROCESS_TERMINATION_RESERVATIONS>,
    /// Capacity reserved by live threads, or by thread-termination records that the lifecycle owner
    /// or the thread-exit observer did not receive yet.
    thread_termination_reservations: LifecycleReservationPool<THREAD_TERMINATION_RESERVATIONS>,
    /// Does the lifecycle owner need a deferred wakeup attempt?
    lifecycle_wakeup_pending: bool,
    /// Was the lifecycle owner ruled out? If so, lifecycle records release their reservations as
    /// they commit instead of being queued.
    ownerless: bool,
    /// Process that receives a copy of every thread-termination record, if any.
    thread_exit_observer: Option<ProcessIdentifier>,
    /// Copies of thread-termination records for the thread-exit observer, in production order.
    thread_exits: ThreadExitQueue,
    /// Does the thread-exit observer need a deferred wakeup attempt?
    thread_exit_wakeup_pending: bool,
    /// Has terminal shutdown disposal already run?
    disposed: bool,
}

impl DeliveryBroker {
    ///
    /// # Description
    ///
    /// Creates an empty delivery broker with preallocated lifecycle storage.
    ///
    /// # Returns
    ///
    /// Upon success, an empty delivery broker is returned. Otherwise, an error is returned.
    ///
    /// # Errors
    ///
    /// This function returns an error if the lifecycle queue cannot be preallocated.
    ///
    pub(super) fn new() -> Result<Self, Error> {
        let lifecycle: LifecycleQueue = LifecycleQueue::new().inspect_err(|error| {
            error!("failed to preallocate lifecycle queue (error={error:?})");
        })?;

        Ok(Self {
            next_sequence: Some(DeliverySequence::new(0)),
            lifecycle,
            creation_reservations: LifecycleReservationPool::new(),
            termination_reservations: LifecycleReservationPool::new(),
            thread_termination_reservations: LifecycleReservationPool::new(),
            lifecycle_wakeup_pending: false,
            ownerless: false,
            thread_exit_observer: None,
            thread_exits: ThreadExitQueue::new(),
            thread_exit_wakeup_pending: false,
            disposed: false,
        })
    }

    ///
    /// # Description
    ///
    /// Allocates a sequence number for an item that is about to commit to kernel storage.
    ///
    /// # Returns
    ///
    /// The allocated sequence number.
    ///
    /// # Panics
    ///
    /// This function panics if the delivery sequence is exhausted. Continuing after exhaustion
    /// would silently reorder delivery-domain items.
    ///
    pub(super) fn allocate_sequence(&mut self) -> DeliverySequence {
        match self.try_allocate_sequence() {
            Some(sequence) => sequence,
            // Reaching this branch would require allocating all 2^64 sequence numbers first,
            // which is unlikely to happen during the kernel's lifetime.
            None => unreachable!("delivery sequence exhausted"),
        }
    }

    /// Attempts to allocate the next delivery sequence without applying the fatal exhaustion
    /// policy used by [`Self::allocate_sequence`].
    fn try_allocate_sequence(&mut self) -> Option<DeliverySequence> {
        let sequence: DeliverySequence = self.next_sequence?;
        self.next_sequence = sequence.checked_next();
        Some(sequence)
    }

    ///
    /// # Description
    ///
    /// Reserves capacity for a process-creation record and the future termination of that process.
    ///
    /// # Returns
    ///
    /// Upon success, a creation reservation is returned. Otherwise, an error is returned instead.
    ///
    /// # Errors
    ///
    /// This function returns an [`ErrorCode::OutOfMemory`] error if creation or termination capacity
    /// is exhausted, which is how undelivered records backpressure process creation.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed.
    ///
    pub(super) fn try_reserve_creation(&mut self) -> Result<LifecycleCreationReservation, Error> {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        if !self.creation_reservations.try_reserve() {
            return Err(Self::reservation_error());
        }
        if !self.termination_reservations.try_reserve() {
            self.creation_reservations.release();
            return Err(Self::reservation_error());
        }

        Ok(LifecycleCreationReservation::new())
    }

    ///
    /// # Description
    ///
    /// Builds the deterministic lifecycle-capacity backpressure error.
    ///
    /// # Returns
    ///
    /// An [`ErrorCode::OutOfMemory`] error describing exhausted lifecycle capacity.
    ///
    fn reservation_error() -> Error {
        let reason: &str = "process lifecycle capacity exhausted";
        error!("{reason}");
        Error::new(ErrorCode::OutOfMemory, reason)
    }

    ///
    /// # Description
    ///
    /// Cancels a process-creation reservation.
    ///
    /// # Parameters
    ///
    /// - `reservation`: Reservation to cancel.
    ///
    pub(super) fn cancel_creation(&mut self, _reservation: LifecycleCreationReservation) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        self.creation_reservations.release();
        self.termination_reservations.release();
    }

    ///
    /// # Description
    ///
    /// Reserves capacity for the future termination of a thread being created.
    ///
    /// # Returns
    ///
    /// Upon success, a thread lifecycle reservation is returned. Otherwise, an error is returned.
    ///
    /// # Errors
    ///
    /// This function returns an [`ErrorCode::OutOfMemory`] error if thread lifecycle capacity is
    /// exhausted, which is how undelivered records backpressure thread creation.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed.
    ///
    pub(super) fn try_reserve_thread_creation(
        &mut self,
    ) -> Result<ThreadLifecycleReservation, Error> {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        if !self.thread_termination_reservations.try_reserve() {
            let reason: &str = "thread lifecycle capacity exhausted";
            error!("{reason}");
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }

        Ok(ThreadLifecycleReservation::new())
    }

    ///
    /// # Description
    ///
    /// Cancels the lifecycle reservation for a thread whose creation did not commit.
    ///
    /// # Parameters
    ///
    /// - `_reservation`: Thread lifecycle reservation to cancel.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed or if the reservation pool
    /// is empty.
    ///
    pub(super) fn cancel_thread_creation(&mut self, _reservation: ThreadLifecycleReservation) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        self.thread_termination_reservations.release();
    }

    ///
    /// # Description
    ///
    /// Transfers a lifecycle reservation into a committed live thread.
    ///
    /// # Parameters
    ///
    /// - `reservation`: Reservation to transfer into the committed thread.
    ///
    /// # Returns
    ///
    /// A capacity credit for the future termination of the committed thread.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed.
    ///
    pub(super) fn commit_thread_creation(
        &mut self,
        reservation: ThreadLifecycleReservation,
    ) -> ThreadLifecycleTerminationCredit {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        reservation.into_credit()
    }

    ///
    /// # Description
    ///
    /// Commits a process-creation record in the ordered delivery domain. If the broker is
    /// ownerless, the record releases its reservation instead of being queued.
    ///
    /// # Parameters
    ///
    /// - `reservation`: Reservation that supplies capacity for this creation and its termination.
    /// - `info`: The process-creation record to queue.
    ///
    /// # Returns
    ///
    /// A capacity credit for the future termination of the created process.
    ///
    pub(super) fn commit_creation(
        &mut self,
        reservation: LifecycleCreationReservation,
        info: ProcessCreationInfo,
    ) -> LifecycleTerminationCredit {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        let (creation_credit, termination_credit) = reservation.into_credits();
        let sequence: DeliverySequence = self.allocate_sequence();
        self.queue_lifecycle(sequence, LifecycleNotification::Creation(info, creation_credit));
        termination_credit
    }

    ///
    /// # Description
    ///
    /// Commits a process-termination record in the ordered delivery domain. If the broker is
    /// ownerless, the record releases its reservation instead of being queued.
    ///
    /// # Parameters
    ///
    /// - `credit`: Capacity credit reserved when the process was created.
    /// - `info`: The process-termination record to queue.
    ///
    pub(super) fn commit_termination(
        &mut self,
        credit: LifecycleTerminationCredit,
        info: ProcessTerminationInfo,
    ) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        let sequence: DeliverySequence = self.allocate_sequence();
        self.queue_lifecycle(sequence, LifecycleNotification::Termination(info, credit));
    }

    ///
    /// # Description
    ///
    /// Commits a thread-termination record in the ordered delivery domain, and queues a copy for
    /// the thread-exit observer, if one is bound. If the broker is ownerless, the original record
    /// is not queued, and the reservation of the thread is released at once or, if the observer
    /// has a copy, when the observer receives it.
    ///
    /// # Parameters
    ///
    /// - `credit`: Capacity credit reserved when the thread was created.
    /// - `info`: Thread-termination record to queue.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed, the delivery sequence is
    /// exhausted, or the preallocated lifecycle or thread-exit queue is full.
    ///
    pub(super) fn commit_thread_termination(
        &mut self,
        credit: ThreadLifecycleTerminationCredit,
        info: ThreadTerminationInfo,
    ) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        let sequence: DeliverySequence = self.allocate_sequence();
        if self.thread_exit_observer.is_some() {
            self.thread_exits.push_back(ThreadExitRecord {
                sequence,
                info,
                owner_received: false,
            });
            self.thread_exit_wakeup_pending = true;
        }
        self.queue_lifecycle(sequence, LifecycleNotification::ThreadTermination(info, credit));
    }

    ///
    /// # Description
    ///
    /// Queues a committed lifecycle record for the lifecycle owner. If the broker is ownerless, the
    /// record is released at once instead, as if the owner had received it.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence of the record.
    /// - `notification`: Lifecycle record to queue.
    ///
    /// # Panics
    ///
    /// This function panics if the preallocated lifecycle queue is full, or if the broker is
    /// ownerless and the reservation pool of the record is empty.
    ///
    fn queue_lifecycle(&mut self, sequence: DeliverySequence, notification: LifecycleNotification) {
        if self.ownerless {
            self.release_notification(sequence, notification);
            return;
        }
        self.lifecycle.push_back((sequence, notification));
        self.lifecycle_wakeup_pending = true;
    }

    ///
    /// # Description
    ///
    /// Returns the sequence number of the oldest buffered lifecycle record.
    ///
    /// # Returns
    ///
    /// The sequence number of the oldest lifecycle record, or [`None`] if none is buffered.
    ///
    pub(super) fn lifecycle_sequence(&self) -> Option<DeliverySequence> {
        self.lifecycle.front().map(|(sequence, _)| *sequence)
    }

    ///
    /// # Description
    ///
    /// Reports whether a buffered lifecycle record should be selected ahead of the eligible mailbox
    /// head, that is, whether it is older than the eligible mailbox message.
    ///
    /// # Parameters
    ///
    /// - `mailbox_sequence`: Sequence number of the eligible mailbox head, if any.
    /// - `lifecycle_eligible`: Whether the receiver owns the lifecycle scheduling-event class.
    ///
    /// # Returns
    ///
    /// `true` if a lifecycle record precedes the eligible mailbox head, otherwise `false`.
    ///
    pub(super) fn lifecycle_precedes(
        &self,
        mailbox_sequence: Option<DeliverySequence>,
        lifecycle_eligible: bool,
    ) -> bool {
        if !lifecycle_eligible {
            return false;
        }

        match (self.lifecycle_sequence(), mailbox_sequence) {
            (Some(lifecycle), Some(mailbox)) => lifecycle < mailbox,
            (Some(_), None) => true,
            _ => false,
        }
    }

    ///
    /// # Description
    ///
    /// Peeks the oldest buffered lifecycle record and serializes it into a message addressed to a
    /// process without removing it.
    ///
    /// # Parameters
    ///
    /// - `owner`: Identifier of the process that owns the lifecycle scheduling-event class.
    ///
    /// # Returns
    ///
    /// The delivery sequence and serialized lifecycle message, or [`None`] if no lifecycle record
    /// is buffered.
    ///
    pub(super) fn peek_lifecycle(
        &self,
        owner: ProcessIdentifier,
    ) -> Option<(DeliverySequence, Message)> {
        self.lifecycle
            .front()
            .map(|(sequence, notification)| (*sequence, notification.to_message(owner)))
    }

    ///
    /// # Description
    ///
    /// Reports whether a delivery sequence identifies the lifecycle record at the head of the
    /// broker queue.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence captured by a lifecycle token.
    ///
    /// # Returns
    ///
    /// `true` if `sequence` identifies the current lifecycle record, otherwise `false`.
    ///
    fn lifecycle_token_is_current(&self, sequence: DeliverySequence) -> bool {
        self.lifecycle_sequence() == Some(sequence)
    }

    ///
    /// # Description
    ///
    /// Commits delivery of the lifecycle record identified by a previously selected sequence,
    /// removing it from the broker queue.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence returned by [`Self::peek_lifecycle`].
    ///
    /// # Panics
    ///
    /// This function panics if `sequence` is stale or does not identify the current lifecycle
    /// record. Such a token indicates a kernel invariant violation under serialized delivery.
    ///
    pub(super) fn commit_lifecycle(&mut self, sequence: DeliverySequence) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        assert!(self.lifecycle_token_is_current(sequence), "stale lifecycle delivery token");
        let (_, notification): LifecycleRecord = match self.lifecycle.pop_front() {
            Some(record) => record,
            None => unreachable!("lifecycle delivery token identifies a missing record"),
        };
        self.release_notification(sequence, notification);
        if self.lifecycle.is_empty() {
            self.lifecycle_wakeup_pending = false;
        }
    }

    ///
    /// # Description
    ///
    /// Releases the reservation transferred into a queued lifecycle record. The reservation of a
    /// thread-termination record whose copy the thread-exit observer did not receive yet is released
    /// when the observer receives the copy instead.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence of the record.
    /// - `notification`: Lifecycle record whose reservation is released.
    ///
    /// # Panics
    ///
    /// This function panics if the reservation pool corresponding to `notification` is empty.
    ///
    fn release_notification(
        &mut self,
        sequence: DeliverySequence,
        notification: LifecycleNotification,
    ) {
        match notification {
            LifecycleNotification::Creation(..) => self.creation_reservations.release(),
            LifecycleNotification::Termination(..) => self.termination_reservations.release(),
            LifecycleNotification::ThreadTermination(..) => {
                match self.thread_exits.find_mut(sequence) {
                    Some(copy) => copy.owner_received = true,
                    None => self.thread_termination_reservations.release(),
                }
            },
        }
    }

    ///
    /// # Description
    ///
    /// Disposes all lifecycle state during terminal shutdown. Queued records are removed as
    /// undelivered and release the exact reservations they own. Any reservation that remains in a
    /// pending creation, live process, or live thread is then released because no further lifecycle
    /// transition can occur after this terminal operation.
    ///
    /// # Returns
    ///
    /// Disposal accounting that distinguishes undelivered records from externally retained
    /// reservations.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed or if lifecycle reservation
    /// accounting is inconsistent.
    ///
    pub(super) fn dispose(&mut self) -> LifecycleDisposal {
        assert!(!self.disposed, "lifecycle delivery was already disposed");
        self.disposed = true;

        // The copies go first, so that the originals that remain queued release the reservations
        // that the copies shared with them.
        self.thread_exit_observer = None;
        let discarded_copies: usize = self.discard_thread_exits();
        let undelivered_records: usize = discarded_copies + self.release_lifecycle_queue();

        let creation_reservations: usize = self.creation_reservations.release_all();
        let termination_reservations: usize = self.termination_reservations.release_all();
        let thread_termination_reservations: usize =
            self.thread_termination_reservations.release_all();
        let process_reservations: usize =
            match creation_reservations.checked_add(termination_reservations) {
                Some(reservations) => reservations,
                None => unreachable!("lifecycle disposal accounting overflow"),
            };
        let retained_reservations: usize =
            match process_reservations.checked_add(thread_termination_reservations) {
                Some(reservations) => reservations,
                None => unreachable!("lifecycle disposal accounting overflow"),
            };

        LifecycleDisposal {
            undelivered_records,
            retained_reservations,
        }
    }

    ///
    /// # Description
    ///
    /// Releases every queued lifecycle record, as if the lifecycle owner had received it.
    ///
    /// # Returns
    ///
    /// The number of released records.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle reservation accounting is inconsistent.
    ///
    fn release_lifecycle_queue(&mut self) -> usize {
        let mut released: usize = 0;
        while let Some((sequence, notification)) = self.lifecycle.pop_front() {
            self.release_notification(sequence, notification);
            released += 1;
        }
        self.lifecycle_wakeup_pending = false;
        released
    }

    ///
    /// # Description
    ///
    /// Rules out the lifecycle owner for good, making the broker ownerless: the records queued so
    /// far are released, as if the owner had received them, and every later record releases its
    /// reservation as it commits. Copies for the thread-exit observer stay queued.
    ///
    /// # Returns
    ///
    /// The number of queued records that were released.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed or if lifecycle reservation
    /// accounting is inconsistent.
    ///
    pub(super) fn make_ownerless(&mut self) -> usize {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        self.ownerless = true;
        self.release_lifecycle_queue()
    }

    ///
    /// # Description
    ///
    /// Reports whether the lifecycle owner was ruled out.
    ///
    /// # Returns
    ///
    /// `true` if lifecycle records release their reservations as they commit, otherwise `false`.
    ///
    pub(super) fn is_ownerless(&self) -> bool {
        self.ownerless
    }

    ///
    /// # Description
    ///
    /// Reports whether at least one lifecycle record is buffered.
    ///
    /// # Returns
    ///
    /// `true` if a lifecycle record is buffered, otherwise `false`.
    ///
    pub(super) fn has_lifecycle(&self) -> bool {
        !self.lifecycle.is_empty()
    }

    ///
    /// # Description
    ///
    /// Marks buffered lifecycle records for a deferred owner wakeup, so a later drain retries the
    /// notification.
    ///
    pub(super) fn request_lifecycle_wakeup(&mut self) {
        if self.has_lifecycle() {
            self.lifecycle_wakeup_pending = true;
        }
    }

    ///
    /// # Description
    ///
    /// Takes the pending lifecycle-owner wakeup request, clearing it in the process.
    ///
    /// # Returns
    ///
    /// `true` if a wakeup request was pending, otherwise `false`.
    ///
    pub(super) fn take_lifecycle_wakeup_request(&mut self) -> bool {
        mem::take(&mut self.lifecycle_wakeup_pending)
    }

    ///
    /// # Description
    ///
    /// Binds the thread-exit observer, which then receives a copy of every thread-termination
    /// record that commits from now on. A previously bound observer is unbound first.
    ///
    /// # Parameters
    ///
    /// - `observer`: Identifier of the observer process.
    ///
    pub(super) fn bind_thread_exit_observer(&mut self, observer: ProcessIdentifier) {
        if let Some(previous) = self.thread_exit_observer {
            warn!("replacing thread-exit observer (previous={previous:?}, observer={observer:?})");
            self.unbind_thread_exit_observer(previous);
        }
        self.thread_exit_observer = Some(observer);
    }

    ///
    /// # Description
    ///
    /// Unbinds a process that terminates from the thread-exit observer role, discarding the copies
    /// that it did not receive.
    ///
    /// # Parameters
    ///
    /// - `process`: Identifier of the process.
    ///
    /// # Returns
    ///
    /// `true` if `process` was the thread-exit observer, otherwise `false`.
    ///
    pub(super) fn unbind_thread_exit_observer(&mut self, process: ProcessIdentifier) -> bool {
        if self.thread_exit_observer != Some(process) {
            return false;
        }
        self.thread_exit_observer = None;
        self.discard_thread_exits();
        true
    }

    ///
    /// # Description
    ///
    /// Discards every queued thread-exit copy. A copy whose original the lifecycle owner already
    /// received releases the reservation of its thread; the original of any other copy releases it
    /// when the owner receives it.
    ///
    /// # Returns
    ///
    /// The number of discarded copies.
    ///
    fn discard_thread_exits(&mut self) -> usize {
        let mut discarded: usize = 0;
        while let Some(copy) = self.thread_exits.pop_front() {
            if copy.owner_received {
                self.thread_termination_reservations.release();
            }
            discarded += 1;
        }
        self.thread_exit_wakeup_pending = false;
        discarded
    }

    ///
    /// # Description
    ///
    /// Reports whether the oldest thread-exit copy should be selected for a receiver ahead of the
    /// oldest other item eligible for it, that is, whether the receiver is the thread-exit observer
    /// and the copy is older than that item.
    ///
    /// # Parameters
    ///
    /// - `receiver`: Identifier of the receiving process.
    /// - `sequence`: Sequence number of the oldest other eligible item, if any.
    ///
    /// # Returns
    ///
    /// `true` if a thread-exit copy precedes the other eligible items, otherwise `false`.
    ///
    pub(super) fn thread_exit_precedes(
        &self,
        receiver: ProcessIdentifier,
        sequence: Option<DeliverySequence>,
    ) -> bool {
        if self.thread_exit_observer != Some(receiver) {
            return false;
        }

        match (self.thread_exits.front().map(|copy| copy.sequence), sequence) {
            (Some(thread_exit), Some(other)) => thread_exit < other,
            (Some(_), None) => true,
            _ => false,
        }
    }

    ///
    /// # Description
    ///
    /// Peeks the oldest thread-exit copy and serializes it into a message addressed to the
    /// observer, without removing it.
    ///
    /// # Parameters
    ///
    /// - `observer`: Identifier of the thread-exit observer.
    ///
    /// # Returns
    ///
    /// The delivery sequence and serialized thread-termination message, or [`None`] if no copy is
    /// queued.
    ///
    pub(super) fn peek_thread_exit(
        &self,
        observer: ProcessIdentifier,
    ) -> Option<(DeliverySequence, Message)> {
        self.thread_exits.front().map(|copy| {
            let info_bytes = copy.info.to_ne_bytes();
            (
                copy.sequence,
                lifecycle_message(MessageType::ThreadTerminationEvent, &info_bytes, observer),
            )
        })
    }

    ///
    /// # Description
    ///
    /// Commits delivery of the thread-exit copy identified by a previously selected sequence,
    /// removing it from the queue.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence returned by [`Self::peek_thread_exit`].
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed, or if `sequence` does not
    /// identify the oldest copy. Such a token indicates a kernel invariant violation under
    /// serialized delivery.
    ///
    pub(super) fn commit_thread_exit(&mut self, sequence: DeliverySequence) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        assert!(
            self.thread_exits.front().map(|copy| copy.sequence) == Some(sequence),
            "stale thread-exit delivery token"
        );
        let copy: ThreadExitRecord = match self.thread_exits.pop_front() {
            Some(copy) => copy,
            None => unreachable!("thread-exit delivery token identifies a missing record"),
        };
        if copy.owner_received {
            self.thread_termination_reservations.release();
        }
        if self.thread_exits.is_empty() {
            self.thread_exit_wakeup_pending = false;
        }
    }

    ///
    /// # Description
    ///
    /// Marks queued thread-exit copies for a deferred observer wakeup, so a later drain retries the
    /// notification.
    ///
    pub(super) fn request_thread_exit_wakeup(&mut self) {
        if !self.thread_exits.is_empty() {
            self.thread_exit_wakeup_pending = true;
        }
    }

    ///
    /// # Description
    ///
    /// Takes the pending thread-exit observer wakeup request, clearing it in the process.
    ///
    /// # Returns
    ///
    /// The identifier of the observer to wake, or [`None`] if no wakeup request was pending.
    ///
    pub(super) fn take_thread_exit_wakeup_request(&mut self) -> Option<ProcessIdentifier> {
        if !mem::take(&mut self.thread_exit_wakeup_pending) {
            return None;
        }
        self.thread_exit_observer
    }
}
