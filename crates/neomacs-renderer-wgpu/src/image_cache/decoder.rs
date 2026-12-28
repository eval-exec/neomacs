//! CPU image decoding has one owner, independent of any GPU generation.
//!
//! Clients submit generation-qualified jobs and observe validated metadata. Only
//! the owner drains pixel outcomes, so attaching a renderer never decodes twice.

use super::*;
use neomacs_display_protocol::ImageFontContext;
use neomacs_display_protocol::ImageSizeLimit;
use std::collections::VecDeque;
use std::sync::Condvar;
use std::time::{Duration, Instant};

/// The CPU decoder and its not-yet-uploaded pixels. Move this owner across GPU
/// recreation rather than replacing the worker pool or decoding requests again.
pub struct ImageDecoder {
    next_id: AtomicU32,
    pub(super) client: ImageDecodeClient,
}

/// Monotonic ticket assigned when a CPU decode enters [`ImageDecoder`].
///
/// Carries causal ordering for whole-cache clears: decodes admitted at or
/// before `through` belong to the cleared cache, while strictly newer tickets
/// survive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ImageAdmissionTicket(u64);

impl ImageAdmissionTicket {
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Result of a synchronous CPU decode wait, carrying the decoder admission
/// ticket assigned when the job entered [`ImageDecoder`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedTerminal {
    pub admission: ImageAdmissionTicket,
    pub result: Result<ImageMetadata, ImageDecodeFailure>,
}

/// Submission and terminal CPU metadata observation, available before GPU setup.
#[derive(Clone)]
pub struct ImageDecodeClient {
    decode_tx: mpsc::Sender<DecodeRequest>,
    shared: Arc<DecodeShared>,
    pub(super) sequence_cache: Arc<ImageSequenceCache>,
}

#[derive(Default)]
pub(super) struct DecodeShared {
    state: Mutex<DecodeState>,
    changed: Condvar,
}

struct DecodeState {
    entries: HashMap<ImageId, DecodeEntry>,
    /// Last admission ticket handed out; zero before any submission.
    next_admission: u64,
    outcomes: VecDeque<WorkerDecodeOutcome>,
    owner_alive: bool,
    retired_sequences: HashSet<ImageSequenceId>,
    retired_before_submission: HashSet<ImageId>,
    retired_through: Option<ImageSequenceId>,
}

impl Default for DecodeState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            next_admission: 0,
            outcomes: VecDeque::new(),
            owner_alive: true,
            retired_sequences: HashSet::new(),
            retired_before_submission: HashSet::new(),
            retired_through: None,
        }
    }
}

impl Drop for ImageDecoder {
    fn drop(&mut self) {
        let mut state = self
            .client
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state.owner_alive = false;
        state.outcomes.clear();
    }
}

struct DecodeEntry {
    load: ImageLoadToken,
    sequence: Option<ImageSequenceId>,
    status: DecodeStatus,
    /// Monotonic admission ticket assigned when this decode was submitted.
    /// A wholesale clear carries the last ticket issued before it, so jobs
    /// submitted later survive the clear (GNU frees what existed then).
    admission: u64,
}

enum DecodeStatus {
    Pending,
    Complete(Result<ImageMetadata, ImageDecodeFailure>),
    Retired,
}

impl DecodeState {
    fn is_current(&self, load: ImageLoadToken) -> bool {
        self.entries.get(&load.image()).is_some_and(|entry| {
            entry.load == load && !matches!(entry.status, DecodeStatus::Retired)
        })
    }

    fn sequence_retired(&self, sequence: ImageSequenceId) -> bool {
        self.retired_sequences.contains(&sequence)
            || self.retired_through.is_some_and(|last| sequence <= last)
    }
}

pub(super) enum DecodeOutputSink {
    Shared(Arc<DecodeShared>),
    #[cfg(test)]
    Channel(mpsc::Sender<WorkerDecodeOutcome>),
}

impl DecodeOutputSink {
    pub(super) fn accepts(&self, load: ImageLoadToken) -> bool {
        match self {
            Self::Shared(shared) => shared
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_current(load),
            #[cfg(test)]
            Self::Channel(_) => true,
        }
    }

    pub(super) fn publish(&self, outcome: WorkerDecodeOutcome) {
        match self {
            Self::Shared(shared) => {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                let load = outcome.load();
                if !state.is_current(load) {
                    return;
                }
                let terminal = match &outcome {
                    WorkerDecodeOutcome::Band { .. } => None,
                    WorkerDecodeOutcome::Ready(decoded) => Some(Ok(decoded.metadata.clone())),
                    WorkerDecodeOutcome::Failed { failure, .. } => Some(Err(failure.clone())),
                };
                if let Some(terminal) = terminal {
                    state
                        .entries
                        .get_mut(&load.image())
                        .expect("current load")
                        .status = DecodeStatus::Complete(terminal);
                    shared.changed.notify_all();
                }
                if state.owner_alive {
                    state.outcomes.push_back(outcome);
                }
            }
            #[cfg(test)]
            Self::Channel(tx) => {
                let _ = tx.send(outcome);
            }
        }
    }
}

impl Default for ImageDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageDecoder {
    #[must_use]
    pub fn new() -> Self {
        let (decode_tx, decode_rx) = mpsc::channel();
        let shared = Arc::new(DecodeShared::default());
        let sequence_cache = Arc::new(ImageSequenceCache::new());
        let decode_rx = Arc::new(Mutex::new(decode_rx));
        let pool_size = ImageDecoderPoolSize::detected();
        for thread_id in 0..pool_size.get() {
            let rx = Arc::clone(&decode_rx);
            let sink = DecodeOutputSink::Shared(Arc::clone(&shared));
            let sequences = Arc::clone(&sequence_cache);
            thread::spawn(move || {
                ImageCache::decoder_thread_pooled(thread_id, rx, sink, sequences)
            });
        }
        Self {
            next_id: AtomicU32::new(1),
            client: ImageDecodeClient {
                decode_tx,
                shared,
                sequence_cache,
            },
        }
    }

    pub(super) fn allocate_image_id(&self) -> ImageId {
        let raw = self
            .next_id
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
                current.checked_add(1)
            })
            .expect("image identity space exhausted");
        ImageId::new(raw)
    }

    #[must_use]
    pub fn client(&self) -> ImageDecodeClient {
        self.client.clone()
    }

    pub(super) fn take_pending(&mut self, loads: &ImageLoadLifecycle) -> Vec<WorkerDecodeOutcome> {
        let mut state = self
            .client
            .shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut ready = Vec::new();
        let mut waiting = VecDeque::new();
        while let Some(outcome) = state.outcomes.pop_front() {
            if !state.is_current(outcome.load()) {
                continue;
            }
            if loads.is_current(outcome.load()) {
                ready.push(outcome);
            } else if !loads.was_admitted(outcome.load()) {
                // The CPU job may finish before its renderer command arrives.
                waiting.push_back(outcome);
            }
        }
        state.outcomes = waiting;
        ready
    }
}

impl ImageDecodeClient {
    pub(super) fn accepts(&self, load: ImageLoadToken) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        !state.retired_before_submission.contains(&load.image())
            && state.entries.get(&load.image()).is_none_or(|entry| {
                load.attempt() > entry.load.attempt()
                    || (entry.load == load && !matches!(entry.status, DecodeStatus::Retired))
            })
    }

    pub(super) fn submit(&self, request: DecodeRequest) {
        let load = request.load;
        let sequence = match &request.source {
            ImageSource::File { sequence, .. } | ImageSource::Data { sequence, .. } => {
                Some(*sequence)
            }
            _ => None,
        };
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            // Retain the completed token too: later GPU adoption must not decode
            // it again, and delayed older requests must never replace a new one.
            if state.retired_before_submission.contains(&load.image())
                || state
                    .entries
                    .get(&load.image())
                    .is_some_and(|entry| load.attempt() <= entry.load.attempt())
                || sequence.is_some_and(|sequence| state.sequence_retired(sequence))
            {
                return;
            }
            if state.entries.contains_key(&load.image()) {
                state
                    .outcomes
                    .retain(|outcome| outcome.load().image() != load.image());
            }
            state.next_admission = state.next_admission.wrapping_add(1);
            let admission = state.next_admission;
            state.entries.insert(
                load.image(),
                DecodeEntry {
                    load,
                    sequence,
                    status: DecodeStatus::Pending,
                    admission,
                },
            );
            self.shared.changed.notify_all();
        }
        if self.decode_tx.send(request).is_err() {
            DecodeOutputSink::Shared(Arc::clone(&self.shared)).publish(
                WorkerDecodeOutcome::Failed {
                    load,
                    failure: ImageDecodeFailure::new(ImageDiagnostic::NotDrawable),
                },
            );
        }
    }

    /// Submit a file decode. Repeating a token is a no-op, even after completion.
    #[allow(clippy::too_many_arguments)]
    pub fn load_file_with_id(
        &self,
        load: ImageLoadToken,
        path: impl AsRef<std::path::Path>,
        size: ImageSizeSpec,
        rotation: ImageRotation,
        realization: ImageRealization,
        colors: ImageColorContext,
        font: ImageFontContext,
        color_symbols: neomacs_display_protocol::ImageColorSymbols,
        platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
        mask: ImageMaskPolicy,
        animation: ImageAnimationPolicy,
        frame: ImageFrameIndex,
        sequence: ImageSequenceId,
        identity: ImageLoadIdentity,
        limit: ImageSizeLimit,
    ) {
        self.submit(DecodeRequest {
            load,
            source: ImageSource::File {
                path: path.as_ref().to_path_buf(),
                sequence,
            },
            size,
            rotation,
            realization,
            colors,
            font,
            color_symbols,
            platform_colors,
            mask,
            animation,
            frame,
            identity,
            limit,
        });
    }

    /// Submit encoded data for full decoding, not merely a header measurement.
    #[allow(clippy::too_many_arguments)]
    pub fn load_data_with_id(
        &self,
        load: ImageLoadToken,
        data: EncodedBytes,
        size: ImageSizeSpec,
        rotation: ImageRotation,
        realization: ImageRealization,
        colors: ImageColorContext,
        font: ImageFontContext,
        color_symbols: neomacs_display_protocol::ImageColorSymbols,
        platform_colors: std::sync::Arc<neomacs_display_protocol::PlatformColorMap>,
        mask: ImageMaskPolicy,
        animation: ImageAnimationPolicy,
        frame: ImageFrameIndex,
        sequence: ImageSequenceId,
        resources: crate::SvgResourceContext,
        identity: ImageLoadIdentity,
        limit: ImageSizeLimit,
    ) {
        self.submit(DecodeRequest {
            load,
            source: ImageSource::Data {
                data,
                resources,
                sequence,
            },
            size,
            rotation,
            realization,
            colors,
            font,
            color_symbols,
            platform_colors,
            mask,
            animation,
            frame,
            identity,
            limit,
        });
    }

    /// Wait for this exact generation's fully decoded metadata. Retirement or
    /// supersession terminates the wait; neither can publish an older result.
    #[must_use]
    pub fn wait_for_terminal(
        &self,
        load: ImageLoadToken,
        timeout: Duration,
    ) -> Option<Result<ImageMetadata, ImageDecodeFailure>> {
        self.wait_for_terminal_with_admission(load, timeout)
            .map(|terminal| terminal.result)
    }

    /// Wait for this exact generation's fully decoded metadata together with
    /// the monotonic admission ticket assigned when it entered the decoder.
    #[must_use]
    pub fn wait_for_terminal_with_admission(
        &self,
        load: ImageLoadToken,
        timeout: Duration,
    ) -> Option<DecodedTerminal> {
        let started = Instant::now();
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.retired_before_submission.contains(&load.image()) {
                return None;
            }
            if let Some(entry) = state.entries.get(&load.image()) {
                if entry.load.attempt() > load.attempt() {
                    return None;
                }
                if entry.load == load {
                    match &entry.status {
                        DecodeStatus::Complete(result) => {
                            return Some(DecodedTerminal {
                                admission: ImageAdmissionTicket::new(entry.admission),
                                result: result.clone(),
                            });
                        }
                        DecodeStatus::Retired => return None,
                        DecodeStatus::Pending => {}
                    }
                }
                // An older entry can remain while this newer request is still
                // resolving its source off-thread. Wait for its admission.
            }
            let remaining = timeout.checked_sub(started.elapsed())?;
            let (next, _) = self
                .shared
                .changed
                .wait_timeout(state, remaining)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    }

    /// Invalidate CPU outcomes immediately, including pixels awaiting a GPU.
    pub fn retire_image(&self, image: ImageId) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = state.entries.get_mut(&image) {
            entry.status = DecodeStatus::Retired;
        } else {
            // A deferred path resolver may not have submitted its job yet.
            // Catalog invalidation allocates a fresh ID: this never-admitted
            // identity is retired permanently, including its delayed request.
            state.retired_before_submission.insert(image);
        }
        state
            .outcomes
            .retain(|outcome| outcome.load().image() != image);
        self.shared.changed.notify_all();
    }

    pub fn retire_sequence(&self, retirement: ImageSequenceRetirement) -> Vec<ImageLoadToken> {
        self.sequence_cache.retire(retirement);
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        match retirement {
            ImageSequenceRetirement::One(sequence) => {
                state.retired_sequences.insert(sequence);
            }
            ImageSequenceRetirement::AllocatedThrough(last) => {
                state.retired_through =
                    Some(state.retired_through.map_or(last, |old| old.max(last)));
                state.retired_sequences.retain(|sequence| *sequence > last);
            }
        }
        let retired: Vec<(ImageId, ImageLoadToken)> = state
            .entries
            .iter()
            .filter_map(|(image, entry)| {
                (!matches!(entry.status, DecodeStatus::Retired))
                    .then_some(entry.sequence)
                    .flatten()
                    .filter(|sequence| state.sequence_retired(*sequence))
                    .map(|_| (*image, entry.load))
            })
            .collect();
        let retired_ids: HashSet<ImageId> = retired.iter().map(|(image, _)| *image).collect();
        for &(image, _) in &retired {
            if let Some(entry) = state.entries.get_mut(&image) {
                entry.status = DecodeStatus::Retired;
            }
        }
        state
            .outcomes
            .retain(|outcome| !retired_ids.contains(&outcome.load().image()));
        self.shared.changed.notify_all();
        retired.into_iter().map(|(_, load)| load).collect()
    }

    /// The admission ticket most recently issued by this shared decoder.
    /// Taken before a wholesale clear so the renderer can free exactly the
    /// jobs admitted up to that point and leave later submissions alone.
    #[must_use]
    pub fn admission_ticket(&self) -> u64 {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        state.next_admission
    }

    /// Retire every decode admitted at or before `through`, plus every image
    /// the renderer has already admitted in `renderer_admitted`.
    ///
    /// Jobs submitted after the ticket (an eager CPU decode issued after the
    /// clear was requested) survive, which is what GNU's synchronous clear
    /// leaves behind. The second clause covers loads the renderer starts
    /// itself -- toolbar icons and ID-less `load_image_*` calls: their CPU
    /// submission can carry a newer ticket, but their render command already
    /// preceded the clear in renderer order, so GNU's clear frees them too.
    /// Without it their outcome could never be admitted again after
    /// `ImageCache::clear` drops the load lifecycle, leaking the pixels.
    ///
    /// A caller that wants every decode retired passes the current
    /// [`Self::admission_ticket`]; no production path passes a synthetic
    /// maximum.
    pub(super) fn clear_through(&self, through: u64, renderer_admitted: &[ImageId]) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        let retired: HashSet<_> = state
            .entries
            .iter()
            .filter_map(|(image, entry)| {
                (entry.admission <= through || renderer_admitted.contains(image)).then_some(*image)
            })
            .collect();
        for image in &retired {
            if let Some(entry) = state.entries.get_mut(image) {
                entry.status = DecodeStatus::Retired;
            }
        }
        state
            .outcomes
            .retain(|outcome| !retired.contains(&outcome.load().image()));
        self.shared.changed.notify_all();
    }
}

#[cfg(test)]
#[path = "tests/image_decoder_test.rs"]
mod tests;
