// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    DeliveryBroker,
    DeliverySequence,
    LifecycleQueue,
    LifecycleReservationPool,
    ThreadExitQueue,
    LIFECYCLE_CAPACITY,
    PROCESS_CREATION_RESERVATIONS,
    THREAD_EXIT_CAPACITY,
    THREAD_TERMINATION_RESERVATIONS,
};
use crate::pm::process::{
    LifecycleCreationReservation,
    LifecycleTerminationCredit,
    ThreadLifecycleReservation,
    ThreadLifecycleTerminationCredit,
};
use ::sys::{
    event::{
        ProcessCreationInfo,
        ProcessRole,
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
    ExitStatus,
};

//==================================================================================================
// Test Helpers
//==================================================================================================

impl<const CAPACITY: usize> LifecycleReservationPool<CAPACITY> {
    ///
    /// # Description
    ///
    /// Reports how many slots are reserved.
    ///
    /// # Returns
    ///
    /// The number of reserved slots.
    ///
    fn in_use(&self) -> usize {
        self.in_use
    }
}

impl LifecycleQueue {
    ///
    /// # Description
    ///
    /// Reports how many records are buffered.
    ///
    /// # Returns
    ///
    /// The number of buffered records.
    ///
    fn len(&self) -> usize {
        self.len
    }
}

impl ThreadExitQueue {
    /// Reports how many records are queued.
    fn len(&self) -> usize {
        self.len
    }
}

impl DeliveryBroker {
    /// Sets the next sequence number for an in-kernel boundary test.
    fn set_next_sequence(&mut self, sequence: DeliverySequence) {
        self.next_sequence = Some(sequence);
    }

    /// Reports whether the delivery sequence is exhausted.
    fn sequence_is_exhausted(&self) -> bool {
        self.next_sequence.is_none()
    }

    ///
    /// # Description
    ///
    /// Reports the amount of lifecycle capacity currently committed or reserved.
    ///
    /// # Returns
    ///
    /// The number of lifecycle slots committed or reserved, or [`None`] if accounting overflows.
    ///
    pub(in crate::pm::process::manager) fn capacity_in_use(&self) -> Option<usize> {
        self.creation_reservations
            .in_use()
            .checked_add(self.termination_reservations.in_use())
            .and_then(|capacity| {
                capacity.checked_add(self.thread_termination_reservations.in_use())
            })
    }

    ///
    /// # Description
    ///
    /// Releases a termination credit when a test process terminates without producing a lifecycle
    /// record.
    ///
    /// # Parameters
    ///
    /// - `credit`: Process-termination capacity credit to release.
    ///
    /// # Panics
    ///
    /// This function panics if lifecycle delivery was already disposed or if the reservation pool
    /// is empty.
    ///
    pub(in crate::pm::process::manager) fn release_termination(
        &mut self,
        _credit: LifecycleTerminationCredit,
    ) {
        assert!(!self.disposed, "lifecycle delivery used after disposal");
        self.termination_reservations.release();
    }

    ///
    /// # Description
    ///
    /// Exposes the lifecycle-token invariant to in-kernel tests.
    ///
    /// # Parameters
    ///
    /// - `sequence`: Delivery sequence captured by the token under test.
    ///
    /// # Returns
    ///
    /// `true` if `sequence` identifies the current lifecycle record, otherwise `false`.
    ///
    pub(in crate::pm::process::manager) fn test_lifecycle_token_is_current(
        &self,
        sequence: DeliverySequence,
    ) -> bool {
        self.lifecycle_token_is_current(sequence)
    }
}

///
/// # Description
///
/// Creates a delivery sequence fixture through the production owner layer for in-kernel tests.
///
/// # Parameters
///
/// - `value`: Raw value to store in the fixture.
///
/// # Returns
///
/// A delivery sequence containing `value`.
///
pub(crate) const fn new_test_delivery_sequence(value: u64) -> DeliverySequence {
    DeliverySequence::new(value)
}

///
/// # Description
///
/// Creates a lifecycle broker for an in-kernel test.
///
/// # Returns
///
/// The broker fixture, or [`None`] if it could not be created.
///
fn new_broker() -> Option<DeliveryBroker> {
    match DeliveryBroker::new() {
        Ok(broker) => Some(broker),
        Err(error) => {
            error!("failed to create lifecycle broker fixture (error={error:?})");
            None
        },
    }
}

///
/// # Description
///
/// Selects and commits the lifecycle record at the head of a broker queue.
///
/// # Parameters
///
/// - `broker`: Delivery broker whose head record should be committed.
///
/// # Returns
///
/// `true` if a lifecycle record was present and committed, otherwise `false`.
///
fn commit_lifecycle(broker: &mut DeliveryBroker) -> bool {
    let Some((sequence, _message)) = broker.peek_lifecycle(ProcessIdentifier::KERNEL) else {
        return false;
    };
    broker.commit_lifecycle(sequence);
    true
}

///
/// # Description
///
/// Verifies that delivery sequence exhaustion is detected instead of wrapping.
///
/// # Returns
///
/// `true` if terminal sequence allocation is accepted exactly once, otherwise `false`.
///
fn test_delivery_sequence_exhaustion_is_detected() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    broker.set_next_sequence(DeliverySequence::new(u64::MAX));
    if broker.try_allocate_sequence() != Some(DeliverySequence::new(u64::MAX)) {
        error!("delivery broker did not allocate the terminal sequence value");
        return false;
    }
    if broker.try_allocate_sequence().is_some() || !broker.sequence_is_exhausted() {
        error!("delivery broker did not reject allocation after u64::MAX");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies lifecycle reservation ownership across cancel, commit, dequeue, and reuse.
///
/// # Returns
///
/// `true` if every ownership transition releases the expected reservations, otherwise `false`.
///
fn test_lifecycle_reservation_ownership_is_stateful() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };

    let first: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("first lifecycle reservation failed (error={error:?})");
            return false;
        },
    };
    let second: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("second lifecycle reservation failed (error={error:?})");
            return false;
        },
    };
    if broker.capacity_in_use() != Some(4) {
        error!("outstanding lifecycle reservations were accounted incorrectly");
        return false;
    }
    broker.cancel_creation(first);
    broker.cancel_creation(second);
    if broker.capacity_in_use() != Some(0) {
        error!("canceling lifecycle reservations did not release capacity");
        return false;
    }

    let reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("released lifecycle capacity was not reusable (error={error:?})");
            return false;
        },
    };
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);
    let credit: LifecycleTerminationCredit = broker.commit_creation(
        reservation,
        ProcessCreationInfo::new(pid, ProcessIdentifier::KERNEL, ProcessRole::User),
    );
    if broker.capacity_in_use() != Some(2) {
        error!("creation commit did not preserve its termination capacity");
        return false;
    }
    if !commit_lifecycle(&mut broker) || broker.capacity_in_use() != Some(1) {
        error!("creation dequeue did not retain exactly one termination credit");
        return false;
    }

    broker.commit_termination(
        credit,
        ProcessTerminationInfo::new(
            pid,
            ExitStatus::ok(),
            ProcessIdentifier::KERNEL,
            ProcessRole::User,
        ),
    );
    if broker.capacity_in_use() != Some(1) {
        error!("termination commit changed reserved lifecycle capacity");
        return false;
    }
    if !commit_lifecycle(&mut broker) || broker.capacity_in_use() != Some(0) {
        error!("termination dequeue did not release lifecycle capacity");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies thread lifecycle ownership across cancellation, commit, delivery, and reuse.
///
/// # Returns
///
/// `true` if every ownership transition preserves the expected capacity accounting, otherwise
/// `false`.
///
fn test_thread_lifecycle_reservation_ownership_is_stateful() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };

    let cancelled: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("thread lifecycle reservation failed (error={error:?})");
            return false;
        },
    };
    broker.cancel_thread_creation(cancelled);
    if broker.capacity_in_use() != Some(0) {
        error!("canceling a thread lifecycle reservation did not release capacity");
        return false;
    }

    let reservation: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("released thread lifecycle capacity was not reusable (error={error:?})");
            return false;
        },
    };
    let credit: ThreadLifecycleTerminationCredit = broker.commit_thread_creation(reservation);
    if broker.capacity_in_use() != Some(1) || broker.has_lifecycle() {
        error!("thread creation commit changed reservation ownership or queued a record");
        return false;
    }

    let info: ThreadTerminationInfo = ThreadTerminationInfo::new(
        ProcessIdentifier::from(3),
        ThreadIdentifier::from(7),
        ExitStatus::from(11_u32),
    );
    broker.commit_thread_termination(credit, info);
    let Some((_sequence, message)) = broker.peek_lifecycle(ProcessIdentifier::KERNEL) else {
        error!("committed thread termination record was not selectable");
        return false;
    };
    let info_bytes = info.to_ne_bytes();
    if message.message_type != MessageType::ThreadTerminationEvent
        || message.payload[..info_bytes.len()] != info_bytes
    {
        error!("thread termination record was serialized incorrectly");
        return false;
    }
    if !commit_lifecycle(&mut broker) || broker.capacity_in_use() != Some(0) {
        error!("thread termination dequeue did not release lifecycle capacity");
        return false;
    }

    true
}

/// Verifies a failed termination reservation rolls back the creation slot acquired first.
fn test_termination_reservation_failure_rolls_back_creation() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    for _ in 0..::config::kernel::MAX_PROCESSES {
        if !broker.termination_reservations.try_reserve() {
            error!("termination pool exhausted too early");
            return false;
        }
    }
    if broker.creation_reservations.in_use() != 0
        || broker.termination_reservations.in_use() != ::config::kernel::MAX_PROCESSES
    {
        error!("termination-only pressure produced incorrect reservation accounting");
        return false;
    }

    match broker.try_reserve_creation() {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("termination-pool rejection returned wrong error (error={error:?})");
            return false;
        },
        Ok(_) => {
            error!("creation succeeded despite an exhausted termination pool");
            return false;
        },
    }
    if broker.creation_reservations.in_use() != 0
        || broker.termination_reservations.in_use() != ::config::kernel::MAX_PROCESSES
    {
        error!("failed termination reservation leaked its provisional creation slot");
        return false;
    }

    if broker.termination_reservations.release_all() != ::config::kernel::MAX_PROCESSES {
        error!("termination-pool fixture released an unexpected reservation count");
        return false;
    }
    broker.capacity_in_use() == Some(0)
}

///
/// # Description
///
/// Verifies deterministic backpressure and recovery while the lifecycle consumer is stalled.
/// Every admitted process immediately terminates, proving that termination enqueue remains
/// infallible even as all preallocated reservation pools and the queue become full. The test
/// then drains and refills part of the queue to exercise ring wraparound before releasing all
/// capacity through transactional dequeue.
///
/// # Returns
///
/// `true` if capacity backpressures, wraps, drains, and becomes reusable, otherwise `false`.
///
fn test_stalled_lifecycle_consumer_backpressures_and_recovers() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);
    let creation: ProcessCreationInfo =
        ProcessCreationInfo::new(pid, ProcessIdentifier::KERNEL, ProcessRole::User);
    let termination: ProcessTerminationInfo = ProcessTerminationInfo::new(
        pid,
        ExitStatus::ok(),
        ProcessIdentifier::KERNEL,
        ProcessRole::User,
    );

    for _ in 0..::config::kernel::MAX_PROCESSES {
        let reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("lifecycle capacity exhausted too early (error={error:?})");
                return false;
            },
        };
        let credit: LifecycleTerminationCredit = broker.commit_creation(reservation, creation);
        broker.commit_termination(credit, termination);
    }
    let thread_termination: ThreadTerminationInfo =
        ThreadTerminationInfo::new(pid, ThreadIdentifier::from(1), ExitStatus::ok());
    for _ in 0..THREAD_TERMINATION_RESERVATIONS {
        let reservation: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("thread lifecycle capacity exhausted too early (error={error:?})");
                return false;
            },
        };
        let credit: ThreadLifecycleTerminationCredit = broker.commit_thread_creation(reservation);
        broker.commit_thread_termination(credit, thread_termination);
    }

    if broker.capacity_in_use() != Some(LIFECYCLE_CAPACITY)
        || broker.lifecycle.len() != LIFECYCLE_CAPACITY
    {
        error!("stalled lifecycle consumer did not retain all reserved records");
        return false;
    }
    match broker.try_reserve_creation() {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("lifecycle backpressure returned the wrong error (error={error:?})");
            return false;
        },
        Ok(_) => {
            error!("lifecycle creation exceeded preallocated capacity");
            return false;
        },
    }
    if broker.capacity_in_use() != Some(LIFECYCLE_CAPACITY) {
        error!("rejected lifecycle reservation changed pool accounting");
        return false;
    }

    let refill_processes: usize = ::config::kernel::MAX_PROCESSES / 2;
    for _ in 0..2 * refill_processes {
        if !commit_lifecycle(&mut broker) {
            error!("lifecycle queue drained before the requested partial dequeue");
            return false;
        }
    }
    for _ in 0..refill_processes {
        let reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("drained lifecycle capacity was not reusable (error={error:?})");
                return false;
            },
        };
        let credit: LifecycleTerminationCredit = broker.commit_creation(reservation, creation);
        broker.commit_termination(credit, termination);
    }
    if broker.capacity_in_use() != Some(LIFECYCLE_CAPACITY) {
        error!("wrapped lifecycle queue did not return to full capacity");
        return false;
    }

    while commit_lifecycle(&mut broker) {}
    if broker.capacity_in_use() != Some(0) || broker.has_lifecycle() {
        error!("transactional lifecycle drain did not release every reservation");
        return false;
    }
    let recovered: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("lifecycle creation did not recover after drain (error={error:?})");
            return false;
        },
    };
    broker.cancel_creation(recovered);
    broker.capacity_in_use() == Some(0)
}

///
/// # Description
///
/// Verifies terminal disposal releases queued and externally retained reservations separately.
///
/// # Returns
///
/// `true` if disposal reports and releases all queued and retained reservations, otherwise
/// `false`.
///
fn test_lifecycle_shutdown_disposal_accounts_undelivered_state() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);
    let creation: ProcessCreationInfo =
        ProcessCreationInfo::new(pid, ProcessIdentifier::KERNEL, ProcessRole::User);
    let termination: ProcessTerminationInfo = ProcessTerminationInfo::new(
        pid,
        ExitStatus::ok(),
        ProcessIdentifier::KERNEL,
        ProcessRole::User,
    );

    let live_reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve live-process fixture (error={error:?})");
            return false;
        },
    };
    let _live_termination_credit: LifecycleTerminationCredit =
        broker.commit_creation(live_reservation, creation);

    let terminated_reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve terminated-process fixture (error={error:?})");
            return false;
        },
    };
    let terminated_credit: LifecycleTerminationCredit =
        broker.commit_creation(terminated_reservation, creation);
    broker.commit_termination(terminated_credit, termination);

    let _pending_reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve pending-process fixture (error={error:?})");
            return false;
        },
    };
    let live_thread_reservation: ThreadLifecycleReservation =
        match broker.try_reserve_thread_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("failed to reserve live-thread fixture (error={error:?})");
                return false;
            },
        };
    let _live_thread_credit: ThreadLifecycleTerminationCredit =
        broker.commit_thread_creation(live_thread_reservation);
    let terminated_thread_reservation: ThreadLifecycleReservation =
        match broker.try_reserve_thread_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("failed to reserve terminated-thread fixture (error={error:?})");
                return false;
            },
        };
    let terminated_thread_credit: ThreadLifecycleTerminationCredit =
        broker.commit_thread_creation(terminated_thread_reservation);
    broker.commit_thread_termination(
        terminated_thread_credit,
        ThreadTerminationInfo::new(pid, ThreadIdentifier::from(1), ExitStatus::ok()),
    );
    let _pending_thread_reservation: ThreadLifecycleReservation =
        match broker.try_reserve_thread_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("failed to reserve pending-thread fixture (error={error:?})");
                return false;
            },
        };
    let disposal = broker.dispose();
    if disposal.undelivered_records != 4 || disposal.retained_reservations != 5 {
        error!(
            "lifecycle shutdown disposal reported incorrect accounting (undelivered={}, \
             retained={})",
            disposal.undelivered_records, disposal.retained_reservations
        );
        return false;
    }
    if broker.capacity_in_use() != Some(0)
        || broker.has_lifecycle()
        || broker.take_lifecycle_wakeup_request()
    {
        error!("lifecycle shutdown disposal retained broker state");
        return false;
    }
    true
}
///
/// # Description
///
/// Returns the identifier of the thread-exit observer of the in-kernel tests.
///
/// # Returns
///
/// The identifier of the thread-exit observer.
///
fn observer_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(3)
}

///
/// # Description
///
/// Commits the creation and the termination of a thread, as a production thread does.
///
/// # Parameters
///
/// - `broker`: Delivery broker that receives the thread-termination record.
/// - `tid`: Identifier of the thread that terminates.
///
/// # Returns
///
/// `true` if thread lifecycle capacity was available, otherwise `false`.
///
fn commit_thread_lifecycle(broker: &mut DeliveryBroker, tid: i32) -> bool {
    let reservation: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("thread lifecycle capacity exhausted too early (error={error:?})");
            return false;
        },
    };
    let credit: ThreadLifecycleTerminationCredit = broker.commit_thread_creation(reservation);
    let pid: ProcessIdentifier = ProcessIdentifier::from(7);
    let info: ThreadTerminationInfo =
        ThreadTerminationInfo::new(pid, ThreadIdentifier::from(tid), ExitStatus::ok());
    broker.commit_thread_termination(credit, info);
    true
}

///
/// # Description
///
/// Selects and commits the thread-exit copy at the head of a broker queue.
///
/// # Parameters
///
/// - `broker`: Delivery broker whose head copy should be committed.
///
/// # Returns
///
/// The delivery sequence and message of the committed copy, or [`None`] if no copy was queued.
///
fn receive_thread_exit(broker: &mut DeliveryBroker) -> Option<(DeliverySequence, Message)> {
    let (sequence, message): (DeliverySequence, Message) =
        broker.peek_thread_exit(observer_pid())?;
    broker.commit_thread_exit(sequence);
    Some((sequence, message))
}

///
/// # Description
///
/// Verifies that the thread-exit observer receives, and is woken for, a copy of every
/// thread-termination record that commits while it is bound, in production order and under the
/// sequence of the original record.
///
/// # Returns
///
/// `true` if the copies are selected, ordered, and serialized as expected, otherwise `false`.
///
fn test_thread_exit_observer_receives_copies_in_production_order() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let observer: ProcessIdentifier = observer_pid();
    if !commit_thread_lifecycle(&mut broker, 8)
        || broker.thread_exit_precedes(observer, None)
        || broker.take_thread_exit_wakeup_request().is_some()
        || !commit_lifecycle(&mut broker)
    {
        error!("thread termination committed before the observer was bound was copied");
        return false;
    }

    broker.bind_thread_exit_observer(observer);
    let older: DeliverySequence = broker.allocate_sequence();
    if !commit_thread_lifecycle(&mut broker, 9) || !commit_thread_lifecycle(&mut broker, 10) {
        return false;
    }
    let newer: DeliverySequence = broker.allocate_sequence();
    if broker.thread_exit_precedes(observer, Some(older))
        || !broker.thread_exit_precedes(observer, Some(newer))
        || broker.thread_exit_precedes(ProcessIdentifier::from(7), None)
    {
        error!("thread-exit copy was not ordered by its sequence or offered to another process");
        return false;
    }
    if broker.take_thread_exit_wakeup_request() != Some(observer)
        || broker.take_thread_exit_wakeup_request().is_some()
    {
        error!("thread-exit copies did not request exactly one observer wakeup");
        return false;
    }

    for tid in [9, 10] {
        let original: Option<DeliverySequence> = broker.lifecycle_sequence();
        let Some((sequence, message)) = receive_thread_exit(&mut broker) else {
            error!("thread-exit copy was lost (tid={tid})");
            return false;
        };
        let source: MessageSender = message.source;
        let destination: MessageReceiver = message.destination;
        let info_bytes = ThreadTerminationInfo::new(
            ProcessIdentifier::from(7),
            ThreadIdentifier::from(tid),
            ExitStatus::ok(),
        )
        .to_ne_bytes();
        if original != Some(sequence)
            || message.message_type != MessageType::ThreadTerminationEvent
            || source != MessageSender::KERNEL
            || destination.pid != observer
            || message.payload[..info_bytes.len()] != info_bytes
            || !commit_lifecycle(&mut broker)
        {
            error!("thread-exit copy did not match its original record (tid={tid})");
            return false;
        }
    }

    broker.request_thread_exit_wakeup();
    if broker.take_thread_exit_wakeup_request().is_some() || broker.capacity_in_use() != Some(0) {
        error!("delivered thread-exit copies left a wakeup request or a reservation");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that the reservation of a thread is released only when both the lifecycle owner and
/// the thread-exit observer received its termination record, in either order.
///
/// # Returns
///
/// `true` if the last receiver releases the reservation, otherwise `false`.
///
fn test_thread_exit_reservation_is_released_by_last_receiver() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    broker.bind_thread_exit_observer(observer_pid());

    if !commit_thread_lifecycle(&mut broker, 9)
        || !commit_lifecycle(&mut broker)
        || broker.capacity_in_use() != Some(1)
    {
        error!("owner delivery released a reservation that the observer still needs");
        return false;
    }
    if receive_thread_exit(&mut broker).is_none() || broker.capacity_in_use() != Some(0) {
        error!("observer delivery did not release the reservation of the thread");
        return false;
    }

    if !commit_thread_lifecycle(&mut broker, 10)
        || receive_thread_exit(&mut broker).is_none()
        || broker.capacity_in_use() != Some(1)
    {
        error!("observer delivery released a reservation that the owner still needs");
        return false;
    }
    if !commit_lifecycle(&mut broker) || broker.capacity_in_use() != Some(0) {
        error!("owner delivery did not release the reservation of the thread");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that a stalled thread-exit observer backpressures thread creation without losing a
/// copy, and that creation resumes as the observer receives its copies again.
///
/// # Returns
///
/// `true` if creation is backpressured and recovers, and every reservation is released, otherwise
/// `false`.
///
fn test_stalled_thread_exit_observer_backpressures_and_recovers() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    broker.bind_thread_exit_observer(observer_pid());

    for tid in 0..THREAD_TERMINATION_RESERVATIONS {
        let Ok(tid) = i32::try_from(tid) else {
            return false;
        };
        if !commit_thread_lifecycle(&mut broker, tid) || !commit_lifecycle(&mut broker) {
            return false;
        }
    }
    if broker.thread_exits.len() != THREAD_EXIT_CAPACITY
        || broker.capacity_in_use() != Some(THREAD_TERMINATION_RESERVATIONS)
    {
        error!("stalled observer did not retain every copy and reservation");
        return false;
    }
    match broker.try_reserve_thread_creation() {
        Err(error) if error.code == ::sys::error::ErrorCode::OutOfMemory => {},
        Err(error) => {
            error!("observer backpressure returned the wrong error (error={error:?})");
            return false;
        },
        Ok(_) => {
            error!("thread creation exceeded the capacity of a stalled observer");
            return false;
        },
    }

    if receive_thread_exit(&mut broker).is_none()
        || !commit_thread_lifecycle(&mut broker, 100)
        || !commit_lifecycle(&mut broker)
        || broker.thread_exits.len() != THREAD_EXIT_CAPACITY
    {
        error!("a delivered copy did not make thread lifecycle capacity reusable");
        return false;
    }
    while receive_thread_exit(&mut broker).is_some() {}

    broker.capacity_in_use() == Some(0)
}

///
/// # Description
///
/// Verifies that unbinding a terminated thread-exit observer and terminal disposal discard its
/// copies, releasing exactly once the reservations that the copies shared with their originals.
///
/// # Returns
///
/// `true` if unbinding and disposal release the expected state, otherwise `false`.
///
fn test_thread_exit_copies_are_discarded_with_their_observer() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let observer: ProcessIdentifier = observer_pid();
    broker.bind_thread_exit_observer(observer);

    // The owner receives the first record only, so the observer received neither copy.
    if !commit_thread_lifecycle(&mut broker, 9)
        || !commit_thread_lifecycle(&mut broker, 10)
        || !commit_lifecycle(&mut broker)
    {
        return false;
    }
    if broker.unbind_thread_exit_observer(ProcessIdentifier::from(7))
        || !broker.unbind_thread_exit_observer(observer)
        || broker.capacity_in_use() != Some(1)
        || !broker.thread_exits.is_empty()
        || broker.take_thread_exit_wakeup_request().is_some()
    {
        error!("unbinding the observer retained its copies or their reservations");
        return false;
    }
    if !commit_lifecycle(&mut broker)
        || broker.capacity_in_use() != Some(0)
        || !commit_thread_lifecycle(&mut broker, 11)
        || !broker.thread_exits.is_empty()
        || !commit_lifecycle(&mut broker)
    {
        error!("original record or unbound observer mishandled a thread termination");
        return false;
    }

    // A live thread, and a record that only the owner received, remain at shutdown.
    broker.bind_thread_exit_observer(observer);
    let live: ThreadLifecycleReservation = match broker.try_reserve_thread_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve live-thread fixture (error={error:?})");
            return false;
        },
    };
    let _live_credit: ThreadLifecycleTerminationCredit = broker.commit_thread_creation(live);
    if !commit_thread_lifecycle(&mut broker, 12)
        || !commit_thread_lifecycle(&mut broker, 13)
        || !commit_lifecycle(&mut broker)
    {
        return false;
    }
    let disposal = broker.dispose();
    if disposal.undelivered_records != 3
        || disposal.retained_reservations != 1
        || broker.capacity_in_use() != Some(0)
        || !broker.thread_exits.is_empty()
    {
        error!(
            "thread-exit disposal reported incorrect accounting (undelivered={}, retained={})",
            disposal.undelivered_records, disposal.retained_reservations
        );
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that an ownerless broker releases the records queued before it became ownerless, and
/// every later record as it commits, so undelivered records no longer bound creation.
///
/// # Returns
///
/// `true` if every record released its reservation and creation never ran out of lifecycle
/// capacity, otherwise `false`.
///
fn test_ownerless_broker_releases_lifecycle_records() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let pid: ProcessIdentifier = ProcessIdentifier::from(1);
    let creation: ProcessCreationInfo =
        ProcessCreationInfo::new(pid, ProcessIdentifier::KERNEL, ProcessRole::Init);
    let termination: ProcessTerminationInfo = ProcessTerminationInfo::new(
        pid,
        ExitStatus::ok(),
        ProcessIdentifier::KERNEL,
        ProcessRole::Init,
    );

    // The creation of a boot process and the termination of a thread are queued first.
    let boot_reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
        Ok(reservation) => reservation,
        Err(error) => {
            error!("failed to reserve boot-process fixture (error={error:?})");
            return false;
        },
    };
    let boot_credit: LifecycleTerminationCredit =
        broker.commit_creation(boot_reservation, creation);
    if !commit_thread_lifecycle(&mut broker, 1) || broker.is_ownerless() {
        return false;
    }
    if broker.make_ownerless() != 2 || !broker.is_ownerless() {
        error!("ownerless broker did not release the queued records");
        return false;
    }
    if broker.has_lifecycle()
        || broker.take_lifecycle_wakeup_request()
        || broker.capacity_in_use() != Some(1)
    {
        error!("ownerless broker retained queued records or the reservation of a live process");
        return false;
    }

    // Later records release their reservations as they commit, far beyond the reservations.
    broker.commit_termination(boot_credit, termination);
    for tid in 0..2 * THREAD_TERMINATION_RESERVATIONS {
        let Ok(tid) = i32::try_from(tid) else {
            return false;
        };
        if !commit_thread_lifecycle(&mut broker, tid) {
            return false;
        }
    }
    for _ in 0..2 * PROCESS_CREATION_RESERVATIONS {
        let reservation: LifecycleCreationReservation = match broker.try_reserve_creation() {
            Ok(reservation) => reservation,
            Err(error) => {
                error!("ownerless broker ran out of process capacity (error={error:?})");
                return false;
            },
        };
        let credit: LifecycleTerminationCredit = broker.commit_creation(reservation, creation);
        broker.commit_termination(credit, termination);
    }
    if broker.has_lifecycle()
        || broker.take_lifecycle_wakeup_request()
        || broker.capacity_in_use() != Some(0)
    {
        error!("ownerless broker queued a record or retained a reservation after commit");
        return false;
    }

    true
}

///
/// # Description
///
/// Verifies that an ownerless broker still queues copies for the thread-exit observer, and that
/// the receipt of each copy releases the reservation of its thread, whether the original record
/// was queued before the broker became ownerless or committed afterwards.
///
/// # Returns
///
/// `true` if the observer receives every copy and its receipts release every reservation,
/// otherwise `false`.
///
fn test_ownerless_broker_keeps_thread_exit_copies() -> bool {
    let Some(mut broker) = new_broker() else {
        return false;
    };
    let observer: ProcessIdentifier = observer_pid();
    broker.bind_thread_exit_observer(observer);

    if !commit_thread_lifecycle(&mut broker, 9)
        || broker.make_ownerless() != 1
        || !commit_thread_lifecycle(&mut broker, 10)
    {
        return false;
    }
    if broker.has_lifecycle()
        || broker.thread_exits.len() != 2
        || broker.capacity_in_use() != Some(2)
        || broker.take_thread_exit_wakeup_request() != Some(observer)
    {
        error!("ownerless broker did not keep the copies of the observer and their reservations");
        return false;
    }

    for tid in [9, 10] {
        let Some((_sequence, message)) = receive_thread_exit(&mut broker) else {
            error!("thread-exit copy was lost (tid={tid})");
            return false;
        };
        let info_bytes = ThreadTerminationInfo::new(
            ProcessIdentifier::from(7),
            ThreadIdentifier::from(tid),
            ExitStatus::ok(),
        )
        .to_ne_bytes();
        if message.payload[..info_bytes.len()] != info_bytes {
            error!("thread-exit copy did not match its original record (tid={tid})");
            return false;
        }
    }

    broker.capacity_in_use() == Some(0)
}

///
/// # Description
///
/// Runs all delivery broker in-kernel tests.
///
/// # Returns
///
/// `true` if every delivery broker test passes, otherwise `false`.
///
pub(in crate::pm::process::manager) fn test() -> bool {
    let mut passed: bool = true;
    passed &= run_test!(test_delivery_sequence_exhaustion_is_detected);
    passed &= run_test!(test_lifecycle_reservation_ownership_is_stateful);
    passed &= run_test!(test_thread_lifecycle_reservation_ownership_is_stateful);
    passed &= run_test!(test_termination_reservation_failure_rolls_back_creation);
    passed &= run_test!(test_stalled_lifecycle_consumer_backpressures_and_recovers);
    passed &= run_test!(test_lifecycle_shutdown_disposal_accounts_undelivered_state);
    passed &= run_test!(test_thread_exit_observer_receives_copies_in_production_order);
    passed &= run_test!(test_thread_exit_reservation_is_released_by_last_receiver);
    passed &= run_test!(test_stalled_thread_exit_observer_backpressures_and_recovers);
    passed &= run_test!(test_thread_exit_copies_are_discarded_with_their_observer);
    passed &= run_test!(test_ownerless_broker_releases_lifecycle_records);
    passed &= run_test!(test_ownerless_broker_keeps_thread_exit_copies);
    passed
}
