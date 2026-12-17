use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MediaWeight {
    pub(crate) bytes: usize,
    pub(crate) files: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QueueStats {
    pub(crate) bytes: usize,
    pub(crate) high_water_bytes: usize,
    pub(crate) capacity: usize,
    #[cfg(test)]
    pub(crate) media_bytes: usize,
    #[cfg(test)]
    pub(crate) high_water_media_bytes: usize,
    #[cfg(test)]
    pub(crate) media_files: usize,
    #[cfg(test)]
    pub(crate) high_water_media_files: usize,
    pub(crate) len: usize,
    pub(crate) closed: bool,
    pub(crate) coalesced_frames: u64,
    pub(crate) coalesced_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PushError<T> {
    Full(T),
    Closed(T),
    TooLarge(T),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SegmentCoalesce {
    Merged,
    Continue,
    Barrier,
}

/// Parser-proven independence key. Ordered barriers advance the epoch before insertion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ReplacementKey {
    pub(crate) pane: u32,
    pub(crate) local: bool,
    pub(crate) generation: u64,
    pub(crate) epoch: u64,
    pub(crate) image: u32,
    pub(crate) incarnation: u64,
}

struct Entry<T> {
    value: T,
    bytes: usize,
    media: MediaWeight,
    replacement: Option<ReplacementKey>,
}

struct State<T> {
    entries: VecDeque<Entry<T>>,
    base: u64,
    replacements: HashMap<ReplacementKey, u64>,
    coalesced_frames: u64,
    coalesced_bytes: u64,
    bytes: usize,
    high_water_bytes: usize,
    media_bytes: usize,
    high_water_media_bytes: usize,
    media_files: usize,
    high_water_media_files: usize,
    closed: bool,
    wakes: u64,
}

impl<T> State<T> {
    fn remove_front_index(&mut self, entry: &Entry<T>) {
        if let Some(key) = entry.replacement
            && self.replacements.get(&key) == Some(&self.base)
        {
            self.replacements.remove(&key);
        }
        self.base += 1;
    }

    fn replacement_index(&self, key: Option<ReplacementKey>) -> Option<usize> {
        key.and_then(|key| self.replacements.get(&key).copied())
            .and_then(|index| index.checked_sub(self.base))
            .and_then(|index| usize::try_from(index).ok())
    }

    fn replacement_weight(&self, key: Option<ReplacementKey>) -> (usize, MediaWeight) {
        self.replacement_index(key)
            .and_then(|index| self.entries.get(index))
            .map_or((0, MediaWeight::default()), |entry| {
                (entry.bytes, entry.media)
            })
    }

    fn subtract_entry_weight(&mut self, entry: &Entry<T>) {
        self.bytes -= entry.bytes;
        self.media_bytes -= entry.media.bytes;
        self.media_files -= entry.media.files;
    }

    fn record_high_water(&mut self) {
        self.high_water_bytes = self.high_water_bytes.max(self.bytes);
        self.high_water_media_bytes = self.high_water_media_bytes.max(self.media_bytes);
        self.high_water_media_files = self.high_water_media_files.max(self.media_files);
    }
}

/// FIFO queue bounded by retained payload bytes rather than message count.
///
/// Zero-byte control entries remain ordered behind payload already in the queue. Producers may
/// either receive an explicit `Full` result or block until a consumer makes room; closing wakes all
/// blocked producers and consumers.
pub(crate) struct ByteQueue<T> {
    capacity: usize,
    media_bytes: usize,
    media_files: usize,
    state: Mutex<State<T>>,
    changed: Condvar,
}

impl<T> ByteQueue<T> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self::with_media_limits(capacity, 0, 0)
    }

    pub(crate) fn with_media_limits(
        capacity: usize,
        media_bytes: usize,
        media_files: usize,
    ) -> Self {
        Self {
            capacity,
            media_bytes,
            media_files,
            state: Mutex::new(State {
                entries: VecDeque::new(),
                base: 0,
                replacements: HashMap::new(),
                coalesced_frames: 0,
                coalesced_bytes: 0,
                bytes: 0,
                high_water_bytes: 0,
                media_bytes: 0,
                high_water_media_bytes: 0,
                media_files: 0,
                high_water_media_files: 0,
                closed: false,
                wakes: 0,
            }),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn exceeds_entry_limits(&self, bytes: usize, media: MediaWeight) -> bool {
        bytes > self.capacity || media.bytes > self.media_bytes || media.files > self.media_files
    }

    fn fits_in_state(
        &self,
        state: &State<T>,
        bytes: usize,
        media: MediaWeight,
        previous: (usize, MediaWeight),
    ) -> bool {
        state.bytes.saturating_sub(previous.0).saturating_add(bytes) <= self.capacity
            && state
                .media_bytes
                .saturating_sub(previous.1.bytes)
                .saturating_add(media.bytes)
                <= self.media_bytes
            && state
                .media_files
                .saturating_sub(previous.1.files)
                .saturating_add(media.files)
                <= self.media_files
    }

    /// Block until an entry with `(bytes, media)` and optional `key` can be inserted, or until the
    /// queue closes or `shutdown_signal` is raised.
    pub(crate) fn wait_for_capacity(
        &self,
        bytes: usize,
        media: MediaWeight,
        key: Option<ReplacementKey>,
        shutdown_signal: Option<&AtomicBool>,
    ) -> Result<(), PushError<()>> {
        if self.exceeds_entry_limits(bytes, media) {
            return Err(PushError::TooLarge(()));
        }
        let state = self.state.lock().expect("byte queue poisoned");
        let state = self
            .changed
            .wait_while(state, |state| {
                let shutting_down =
                    shutdown_signal.is_some_and(|signal| signal.load(Ordering::Acquire));
                let previous = state.replacement_weight(key);
                !state.closed
                    && !shutting_down
                    && !self.fits_in_state(state, bytes, media, previous)
            })
            .expect("byte queue poisoned");
        if state.closed || shutdown_signal.is_some_and(|signal| signal.load(Ordering::Acquire)) {
            return Err(PushError::Closed(()));
        }
        Ok(())
    }

    /// A replay/reset is a dependency barrier even when the server's producer epoch is unchanged.
    /// Invalidate the replacement index; queued original entries retain their position and bytes.
    pub(crate) fn invalidate_replacements(&self, pane: u32, local: bool) {
        let mut state = self.state.lock().expect("byte queue poisoned");
        state
            .replacements
            .retain(|key, _| key.pane != pane || key.local != local);
    }

    pub(crate) fn clear_replacements(&self) {
        self.state
            .lock()
            .expect("byte queue poisoned")
            .replacements
            .clear();
    }

    pub(crate) fn try_push(&self, value: T, bytes: usize) -> Result<(), PushError<T>> {
        self.try_push_with(value, bytes, |_, _| false)
    }

    pub(crate) fn try_push_with(
        &self,
        value: T,
        bytes: usize,
        coalesce: impl FnOnce(&mut T, &T) -> bool,
    ) -> Result<(), PushError<T>> {
        if bytes > self.capacity {
            return Err(PushError::TooLarge(value));
        }
        let mut state = self.state.lock().expect("byte queue poisoned");
        if state.closed {
            return Err(PushError::Closed(value));
        }
        if state.bytes.saturating_add(bytes) > self.capacity {
            return Err(PushError::Full(value));
        }
        if let Some(back) = state.entries.back_mut()
            && coalesce(&mut back.value, &value)
        {
            back.bytes += bytes;
            state.bytes += bytes;
            state.record_high_water();
            self.changed.notify_all();
            return Ok(());
        }
        state.entries.push_back(Entry {
            value,
            bytes,
            media: MediaWeight::default(),
            replacement: None,
        });
        state.bytes += bytes;
        state.record_high_water();
        self.changed.notify_all();
        Ok(())
    }

    /// Supersede pending independent state in O(1), accounting for reclaimed bytes before
    /// applying capacity. This never merges bytes or replaces an ordered entry.
    #[cfg(test)]
    pub(crate) fn try_push_latest(
        &self,
        value: T,
        bytes: usize,
        key: Option<ReplacementKey>,
    ) -> Result<(), PushError<T>> {
        self.try_push_latest_media(value, bytes, MediaWeight::default(), key)
    }

    pub(crate) fn try_push_latest_media(
        &self,
        value: T,
        bytes: usize,
        media: MediaWeight,
        key: Option<ReplacementKey>,
    ) -> Result<(), PushError<T>> {
        if self.exceeds_entry_limits(bytes, media) {
            return Err(PushError::TooLarge(value));
        }
        let mut state = self.state.lock().expect("byte queue poisoned");
        if state.closed {
            return Err(PushError::Closed(value));
        }
        let index = state.replacement_index(key);
        let previous = index
            .and_then(|index| state.entries.get(index))
            .map_or((0, MediaWeight::default()), |entry| {
                (entry.bytes, entry.media)
            });
        if !self.fits_in_state(&state, bytes, media, previous) {
            return Err(PushError::Full(value));
        }
        let retained = state.bytes.saturating_sub(previous.0).saturating_add(bytes);
        let retained_media_bytes = state
            .media_bytes
            .saturating_sub(previous.1.bytes)
            .saturating_add(media.bytes);
        let retained_media_files = state
            .media_files
            .saturating_sub(previous.1.files)
            .saturating_add(media.files);
        if let Some(entry) = index.and_then(|index| state.entries.get_mut(index)) {
            *entry = Entry {
                value,
                bytes,
                media,
                replacement: key,
            };
            state.coalesced_frames += 1;
            state.coalesced_bytes += previous.0 as u64;
        } else {
            if let Some(key) = key {
                let position = state.base + state.entries.len() as u64;
                state.replacements.insert(key, position);
            }
            state.entries.push_back(Entry {
                value,
                bytes,
                media,
                replacement: key,
            });
        }
        state.bytes = retained;
        state.media_bytes = retained_media_bytes;
        state.media_files = retained_media_files;
        state.record_high_water();
        self.changed.notify_all();
        Ok(())
    }

    pub(crate) fn push_blocking_latest_media(
        &self,
        mut value: T,
        bytes: usize,
        media: MediaWeight,
        key: ReplacementKey,
    ) -> Result<(), PushError<T>> {
        loop {
            match self.try_push_latest_media(value, bytes, media, Some(key)) {
                Err(PushError::Full(returned)) => value = returned,
                result => return result,
            }
            let state = self.state.lock().expect("byte queue poisoned");
            let _state = self
                .changed
                .wait_while(state, |state| {
                    let previous = state.replacement_weight(Some(key));
                    !state.closed && !self.fits_in_state(state, bytes, media, previous)
                })
                .expect("byte queue poisoned");
        }
    }

    pub(crate) fn push_blocking_with(
        &self,
        value: T,
        bytes: usize,
        coalesce: impl FnOnce(&mut T, &T) -> bool,
    ) -> Result<(), PushError<T>> {
        let mut coalesce = Some(coalesce);
        self.push_blocking_within_segment(value, bytes, move |queued, next, _adjacent| {
            if coalesce
                .take()
                .expect("adjacent coalescer called more than once")(queued, next)
            {
                SegmentCoalesce::Merged
            } else {
                SegmentCoalesce::Barrier
            }
        })
    }

    /// Scan the trailing queue segment backward until `coalesce` merges the value or finds a
    /// barrier. Byte accounting includes every original value even when several share one entry.
    ///
    /// Cross-pane output order is intentionally not preserved. Later bytes for pane A may join an
    /// earlier A entry that already sits ahead of pane B. Same-pane byte order and control
    /// barriers stay intact.
    pub(crate) fn push_blocking_within_segment(
        &self,
        value: T,
        bytes: usize,
        coalesce: impl FnMut(&mut T, &T, bool) -> SegmentCoalesce,
    ) -> Result<(), PushError<T>> {
        self.push_blocking_within_segment_media(value, bytes, MediaWeight::default(), coalesce)
    }

    pub(crate) fn push_blocking_within_segment_media(
        &self,
        value: T,
        bytes: usize,
        media: MediaWeight,
        mut coalesce: impl FnMut(&mut T, &T, bool) -> SegmentCoalesce,
    ) -> Result<(), PushError<T>> {
        if self.exceeds_entry_limits(bytes, media) {
            return Err(PushError::TooLarge(value));
        }
        let mut state = self.state.lock().expect("byte queue poisoned");
        while !state.closed
            && !self.fits_in_state(&state, bytes, media, (0, MediaWeight::default()))
        {
            state = self.changed.wait(state).expect("byte queue poisoned");
        }
        if state.closed {
            return Err(PushError::Closed(value));
        }

        let mut merged = false;
        for (offset, entry) in state.entries.iter_mut().rev().enumerate() {
            match coalesce(&mut entry.value, &value, offset == 0) {
                SegmentCoalesce::Merged => {
                    entry.bytes += bytes;
                    entry.media.bytes += media.bytes;
                    entry.media.files += media.files;
                    merged = true;
                    break;
                }
                SegmentCoalesce::Continue => {}
                SegmentCoalesce::Barrier => break,
            }
        }
        if !merged {
            state.entries.push_back(Entry {
                value,
                bytes,
                media,
                replacement: None,
            });
        }
        state.bytes += bytes;
        state.media_bytes += media.bytes;
        state.media_files += media.files;
        state.record_high_water();
        self.changed.notify_all();
        Ok(())
    }

    /// Wait for capacity (preserving `reserve_headroom` bytes for higher-priority producers), then
    /// atomically check `keep` under the queue mutex before inserting `value`.
    ///
    /// Returns `Ok(true)` if inserted, `Ok(false)` if `keep()` returned `false` (stale item
    /// dropped without queueing), or `Err(PushError::Closed)` if closed or stopped while waiting.
    pub(crate) fn push_blocking_if(
        &self,
        value: T,
        bytes: usize,
        reserve_headroom: usize,
        stop_a: Option<&AtomicBool>,
        stop_b: Option<&AtomicBool>,
        keep: impl FnOnce() -> bool,
    ) -> Result<bool, PushError<T>> {
        let media = MediaWeight::default();
        if self.exceeds_entry_limits(bytes, media) {
            return Err(PushError::TooLarge(value));
        }
        let max_fill = self.capacity.saturating_sub(reserve_headroom).max(bytes);
        let stopped = || {
            stop_a.is_some_and(|sig| sig.load(Ordering::Acquire))
                || stop_b.is_some_and(|sig| sig.load(Ordering::Acquire))
        };
        let mut state = self.state.lock().expect("byte queue poisoned");
        while !state.closed && !stopped() && state.bytes.saturating_add(bytes) > max_fill {
            state = self.changed.wait(state).expect("byte queue poisoned");
        }
        if state.closed || stopped() {
            return Err(PushError::Closed(value));
        }
        if !keep() {
            return Ok(false);
        }
        state.entries.push_back(Entry {
            value,
            bytes,
            media,
            replacement: None,
        });
        state.bytes += bytes;
        state.record_high_water();
        self.changed.notify_all();
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn try_pop(&self) -> Option<T> {
        self.try_pop_with_bytes_and_more()
            .map(|(value, _, _)| value)
    }

    pub(crate) fn try_pop_with_bytes_and_more(&self) -> Option<(T, usize, bool)> {
        let mut state = self.state.lock().expect("byte queue poisoned");
        let entry = state.entries.pop_front()?;
        state.remove_front_index(&entry);
        state.subtract_entry_weight(&entry);
        let has_more = !state.entries.is_empty();
        self.changed.notify_all();
        Some((entry.value, entry.bytes, has_more))
    }

    /// Take the first ready entry while leaving blocked streams charged to the ingress budget.
    /// A split tail stays in its original position ahead of that stream's later events.
    pub(crate) fn try_pop_ready(
        &self,
        mut ready: impl FnMut(&T) -> bool,
        split: impl FnOnce(T) -> (T, Option<(T, usize)>),
    ) -> Option<T> {
        let mut state = self.state.lock().expect("byte queue poisoned");
        let index = state.entries.iter().position(|entry| ready(&entry.value))?;
        let entry = state.entries.remove(index)?;
        state.subtract_entry_weight(&entry);
        if index == 0 {
            state.base += 1;
        }
        let (value, tail) = split(entry.value);
        if let Some((value, bytes)) = tail {
            state.entries.insert(
                index,
                Entry {
                    value,
                    bytes,
                    media: MediaWeight::default(),
                    replacement: None,
                },
            );
            state.bytes += bytes;
        }
        // Removing an entry from the middle shifts absolute coalescing indexes. Server ingress
        // has no replacement keys, but keep this operation correct for every ByteQueue caller.
        state.replacements = state
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                entry
                    .replacement
                    .map(|key| (key, state.base + index as u64))
            })
            .collect();
        self.changed.notify_all();
        Some(value)
    }

    /// Interrupt a consumer waiting for work that finishes outside this queue.
    pub(crate) fn wake(&self) {
        self.state.lock().expect("byte queue poisoned").wakes += 1;
        self.changed.notify_all();
    }

    /// Number of [`Self::wake`] calls so far. Read it before checking the outside work.
    pub(crate) fn wakes(&self) -> u64 {
        self.state.lock().expect("byte queue poisoned").wakes
    }

    /// Wait for activity even when every queued stream is blocked on deferred work: until the
    /// queue changes, a wake arrives, or `timeout` elapses. Returns immediately if a wake arrived
    /// after `seen` was read.
    pub(crate) fn wait_for_change(&self, seen: u64, timeout: Duration) {
        let state = self.state.lock().expect("byte queue poisoned");
        if state.wakes != seen {
            return;
        }
        let _ = self
            .changed
            .wait_timeout(state, timeout)
            .expect("byte queue poisoned");
    }

    pub(crate) fn pop_blocking(&self) -> Option<T> {
        let mut state = self.state.lock().expect("byte queue poisoned");
        loop {
            if let Some(entry) = state.entries.pop_front() {
                state.remove_front_index(&entry);
                state.subtract_entry_weight(&entry);
                self.changed.notify_all();
                return Some(entry.value);
            }
            if state.closed {
                return None;
            }
            state = self.changed.wait(state).expect("byte queue poisoned");
        }
    }

    /// Wait until an item is available, the queue closes, a [`Self::wake`] arrives, or `timeout`
    /// elapses. Returns at once if a wake arrived after `seen` was read from [`Self::wakes`].
    ///
    /// The item stays queued for the normal consumer. This is useful when a loop has other work to
    /// perform between wakeup and dequeueing, while still letting producers and outside work
    /// interrupt an idle wait without introducing another notification channel.
    pub(crate) fn wait_for_item_or_wake(&self, seen: u64, timeout: Duration) -> bool {
        self.wait_for_item_after(seen, timeout, || {})
    }

    fn wait_for_item_after(
        &self,
        seen: u64,
        timeout: Duration,
        before_wait: impl FnOnce(),
    ) -> bool {
        let state = self.state.lock().expect("byte queue poisoned");
        if !state.entries.is_empty() || state.closed || state.wakes != seen {
            return !state.entries.is_empty();
        }
        // Tests use this hook to prove that producer notification interrupts the condvar wait. It
        // runs while the queue mutex is still held, immediately before `wait_timeout_while`
        // atomically releases it, so the producer cannot race ahead of the waiter.
        before_wait();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                state.entries.is_empty() && !state.closed && state.wakes == seen
            })
            .expect("byte queue poisoned");
        !state.entries.is_empty()
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().expect("byte queue poisoned");
        state.closed = true;
        self.changed.notify_all();
    }

    pub(crate) fn stats(&self) -> QueueStats {
        let state = self.state.lock().expect("byte queue poisoned");
        QueueStats {
            bytes: state.bytes,
            high_water_bytes: state.high_water_bytes,
            capacity: self.capacity,
            #[cfg(test)]
            media_bytes: state.media_bytes,
            #[cfg(test)]
            high_water_media_bytes: state.high_water_media_bytes,
            #[cfg(test)]
            media_files: state.media_files,
            #[cfg(test)]
            high_water_media_files: state.high_water_media_files,
            len: state.entries.len(),
            closed: state.closed,
            coalesced_frames: state.coalesced_frames,
            coalesced_bytes: state.coalesced_bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    const WAKE_FALLBACK: Duration = Duration::from_secs(5);
    const WAKE_DEADLINE: Duration = Duration::from_millis(500);

    fn replacement(image: u32, epoch: u64) -> ReplacementKey {
        ReplacementKey {
            pane: 1,
            local: false,
            generation: 2,
            epoch,
            image,
            incarnation: 1,
        }
    }

    #[test]
    fn reset_barriers_prevent_same_epoch_replacement_across_replay() {
        let queue = ByteQueue::new(8);
        let key = replacement(7, 1);
        queue.try_push_latest(1, 1, Some(key)).unwrap();
        queue.invalidate_replacements(1, false);
        queue.try_push(2, 1).unwrap();
        queue.try_push_latest(3, 1, Some(key)).unwrap();
        queue.try_push_latest(4, 1, Some(key)).unwrap();
        assert_eq!(queue.try_pop(), Some(1));
        assert_eq!(queue.try_pop(), Some(2));
        assert_eq!(queue.try_pop(), Some(4));
    }

    #[test]
    fn independent_frames_keep_only_latest_at_capacity() {
        let queue = ByteQueue::new(8);
        for frame in 0..100 {
            queue
                .try_push_latest(frame, 8, Some(replacement(7, 0)))
                .unwrap();
        }
        assert_eq!(queue.stats().len, 1);
        assert_eq!(queue.stats().bytes, 8);
        assert_eq!(queue.stats().coalesced_frames, 99);
        assert_eq!(queue.stats().coalesced_bytes, 792);
        assert_eq!(queue.try_pop(), Some(99));
        queue
            .try_push_latest(100, 1, Some(replacement(7, 0)))
            .unwrap();
        assert_eq!(queue.try_pop(), Some(100));
    }

    #[test]
    fn independent_streams_preserve_barriers_and_ordered_bytes() {
        let queue = ByteQueue::new(8);
        queue
            .try_push_latest(1, 1, Some(replacement(7, 0)))
            .unwrap();
        queue
            .try_push_latest(2, 1, Some(replacement(8, 0)))
            .unwrap();
        queue
            .try_push_latest(3, 1, Some(replacement(7, 0)))
            .unwrap();
        queue.try_push_latest(4, 1, None).unwrap();
        queue
            .try_push_latest(5, 1, Some(replacement(7, 1)))
            .unwrap();
        queue
            .try_push_latest(6, 1, Some(replacement(7, 1)))
            .unwrap();
        assert_eq!(queue.try_pop(), Some(3));
        assert_eq!(queue.pop_blocking(), Some(2));
        assert_eq!(queue.try_pop(), Some(4));
        assert_eq!(queue.try_pop(), Some(6));
        assert_eq!(queue.stats().bytes, 0);
    }

    #[test]
    fn preserves_order_and_exact_byte_accounting() {
        let queue = ByteQueue::new(5);
        queue.try_push(vec![1, 2], 2).unwrap();
        queue.try_push(vec![3, 4, 5], 3).unwrap();
        assert_eq!(queue.stats().bytes, 5);
        assert!(matches!(
            queue.try_push(vec![6], 1),
            Err(PushError::Full(_))
        ));
        // A weighted pop also says how many bytes left and whether an entry remains.
        assert_eq!(
            queue.try_pop_with_bytes_and_more(),
            Some((vec![1, 2], 2, true))
        );
        assert_eq!(
            queue.try_pop_with_bytes_and_more(),
            Some((vec![3, 4, 5], 3, false))
        );
        assert_eq!(queue.stats().high_water_bytes, 5);
    }

    #[test]
    fn adjacent_entries_can_coalesce_without_crossing_capacity() {
        let queue = ByteQueue::new(6);
        queue.try_push(vec![1, 2], 2).unwrap();
        queue
            .try_push_with(vec![3, 4], 2, |back, next| {
                back.extend_from_slice(next);
                true
            })
            .unwrap();
        assert_eq!(queue.stats().len, 1);
        assert_eq!(
            queue.try_pop_with_bytes_and_more(),
            Some((vec![1, 2, 3, 4], 4, false))
        );
    }

    #[test]
    fn segment_coalescing_scans_backward_until_a_barrier() {
        let queue = ByteQueue::new(8);
        let coalesce = |queued: &mut (u8, Vec<u8>), next: &(u8, Vec<u8>), _adjacent| {
            if queued.0 == 0 || next.0 == 0 {
                SegmentCoalesce::Barrier
            } else if queued.0 == next.0 {
                queued.1.extend_from_slice(&next.1);
                SegmentCoalesce::Merged
            } else {
                SegmentCoalesce::Continue
            }
        };

        queue
            .push_blocking_within_segment((1, vec![1]), 1, coalesce)
            .unwrap();
        queue
            .push_blocking_within_segment((2, vec![2]), 1, coalesce)
            .unwrap();
        queue
            .push_blocking_within_segment((1, vec![3]), 1, coalesce)
            .unwrap();
        queue
            .push_blocking_within_segment((0, Vec::new()), 0, coalesce)
            .unwrap();
        queue
            .push_blocking_within_segment((1, vec![4]), 1, coalesce)
            .unwrap();

        assert_eq!(queue.stats().bytes, 4);
        assert_eq!(queue.stats().len, 4);
        assert_eq!(queue.try_pop(), Some((1, vec![1, 3])));
        assert_eq!(queue.try_pop(), Some((2, vec![2])));
        assert_eq!(queue.try_pop(), Some((0, Vec::new())));
        assert_eq!(queue.try_pop(), Some((1, vec![4])));
    }

    #[test]
    fn blocked_producer_resumes_without_output_loss() {
        let queue = Arc::new(ByteQueue::new(3));
        queue.try_push(vec![1, 2, 3], 3).unwrap();
        let producer_queue = Arc::clone(&queue);
        let producer = std::thread::spawn(move || {
            producer_queue
                .push_blocking_with(vec![4, 5], 2, |_, _| false)
                .unwrap();
        });
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(queue.stats().bytes, 3);
        assert_eq!(queue.try_pop(), Some(vec![1, 2, 3]));
        producer.join().unwrap();
        assert_eq!(queue.try_pop(), Some(vec![4, 5]));
    }

    #[test]
    fn close_wakes_blocked_producers() {
        let queue = Arc::new(ByteQueue::new(1));
        queue.try_push(1, 1).unwrap();
        let producer_queue = Arc::clone(&queue);
        let producer =
            std::thread::spawn(move || producer_queue.push_blocking_with(2, 1, |_, _| false));
        std::thread::sleep(Duration::from_millis(20));
        queue.close();
        assert_eq!(producer.join().unwrap(), Err(PushError::Closed(2)));
    }

    #[test]
    fn timed_wait_observes_an_item_without_consuming_it() {
        let queue = Arc::new(ByteQueue::new(1));
        let waiting_queue = Arc::clone(&queue);
        let (waiting_tx, waiting_rx) = mpsc::sync_channel(0);
        let (result_tx, result_rx) = mpsc::sync_channel(0);
        let waiter = std::thread::spawn(move || {
            let result = waiting_queue.wait_for_item_after(0, WAKE_FALLBACK, || {
                waiting_tx.send(()).unwrap();
            });
            result_tx.send(result).unwrap();
        });

        waiting_rx.recv_timeout(WAKE_DEADLINE).unwrap();
        queue.try_push(7, 1).unwrap();

        assert!(result_rx.recv_timeout(WAKE_DEADLINE).unwrap());
        waiter.join().unwrap();
        assert_eq!(queue.try_pop(), Some(7));
    }

    #[test]
    fn timed_wait_returns_false_when_the_queue_closes_empty() {
        let queue = Arc::new(ByteQueue::<u8>::new(1));
        let waiting_queue = Arc::clone(&queue);
        let (waiting_tx, waiting_rx) = mpsc::sync_channel(0);
        let (result_tx, result_rx) = mpsc::sync_channel(0);
        let waiter = std::thread::spawn(move || {
            let result = waiting_queue.wait_for_item_after(0, WAKE_FALLBACK, || {
                waiting_tx.send(()).unwrap();
            });
            result_tx.send(result).unwrap();
        });

        waiting_rx.recv_timeout(WAKE_DEADLINE).unwrap();
        queue.close();

        assert!(!result_rx.recv_timeout(WAKE_DEADLINE).unwrap());
        waiter.join().unwrap();
    }

    #[test]
    fn zero_byte_control_stays_behind_queued_payload() {
        let queue = ByteQueue::new(1);
        queue.try_push("output", 1).unwrap();
        queue.try_push("exit", 0).unwrap();
        assert_eq!(queue.try_pop(), Some("output"));
        assert_eq!(queue.try_pop(), Some("exit"));
    }

    #[test]
    fn congested_flood_has_the_same_transcript_as_the_producer() {
        let queue = Arc::new(ByteQueue::new(32));
        let producer_queue = Arc::clone(&queue);
        let expected: Vec<u8> = (0..=255).cycle().take(16 * 1024).collect();
        let producer_bytes = expected.clone();
        let producer = std::thread::spawn(move || {
            for chunk in producer_bytes.chunks(13) {
                producer_queue
                    .push_blocking_with(chunk.to_vec(), chunk.len(), |_, _| false)
                    .unwrap();
            }
            producer_queue.close();
        });

        let mut actual = Vec::new();
        while let Some(chunk) = queue.pop_blocking() {
            actual.extend_from_slice(&chunk);
        }
        producer.join().unwrap();
        assert_eq!(actual, expected);
        assert!(queue.stats().high_water_bytes <= 32);
    }

    #[test]
    fn media_bounds_track_replacements_and_backpressure_distinct_entries() {
        let queue = Arc::new(ByteQueue::with_media_limits(1024, 64, 2));
        let media = MediaWeight {
            bytes: 32,
            files: 1,
        };
        for frame in 0..10 {
            queue
                .try_push_latest_media(frame, 1, media, Some(replacement(7, 0)))
                .unwrap();
        }
        assert_eq!(queue.stats().media_bytes, 32);
        assert_eq!(queue.stats().media_files, 1);
        queue
            .try_push_latest_media(10, 1, media, Some(replacement(8, 0)))
            .unwrap();
        assert_eq!(queue.stats().media_bytes, 64);
        assert_eq!(queue.stats().media_files, 2);
        assert_eq!(
            queue.try_push_latest_media(11, 1, media, Some(replacement(9, 0))),
            Err(PushError::Full(11))
        );
        assert_eq!(
            queue.try_push_latest_media(
                12,
                1,
                MediaWeight {
                    bytes: 65,
                    files: 1
                },
                Some(replacement(9, 0)),
            ),
            Err(PushError::TooLarge(12))
        );
        assert_eq!(queue.try_pop(), Some(9));
        assert_eq!(queue.stats().media_bytes, 32);
        assert_eq!(queue.stats().media_files, 1);
        assert_eq!(queue.try_pop(), Some(10));
        assert_eq!(queue.stats().media_bytes, 0);
        assert_eq!(queue.stats().media_files, 0);
    }
}
