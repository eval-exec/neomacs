//! Feature-gated video host state (`feature = "video"`) for
//! `PrimaryWindowDisplayHost`.
//!
//! Encapsulates `ResolvedVideoRegistry`, host video ID allocation, and all
//! `DisplayHost` video operations behind a single `std::cfg_select!` boundary
//! so `PrimaryWindowDisplayHost` carries one unconditional `video: VideoHostState`
//! field with zero inline `#[cfg(feature = "video")]` branches.

use neomacs_display_protocol::VideoId;
use neomacs_display_runtime::thread_comm::RenderCommand;
use neomacs_video_model::{PlaybackAction, VideoDiagnostics, VideoOpenRequest};
use neovm_core::emacs_core::eval::{ResolvedVideo, VideoResolveRequest};

std::cfg_select! {
    feature = "video" => {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Duration;

        use neomacs_display_runtime::thread_comm::{AssetCommand, VideoSessionCommand};
        use neomacs_video_model::{InitialPlayback, LoopMode, VideoSource};
        use neovm_core::emacs_core::eval::VideoResolveSource;

        const VIDEO_DIAGNOSTICS_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
        const HOST_VIDEO_ID_START: u32 = 0x5000_0000;
        static HOST_VIDEO_ID_ALLOCATOR: AtomicU32 = AtomicU32::new(HOST_VIDEO_ID_START);

        fn next_host_video_id() -> VideoId {
            VideoId::new(HOST_VIDEO_ID_ALLOCATOR.fetch_add(1, Ordering::Relaxed))
        }

        fn video_open_request(request: &VideoResolveRequest) -> Result<VideoOpenRequest, String> {
            let source = match &request.source {
                VideoResolveSource::File(path) => VideoSource::File(
                    path.as_utf8_str()
                        .ok_or_else(|| "video file path must be UTF-8".to_owned())?
                        .into(),
                ),
                VideoResolveSource::Uri(uri) => VideoSource::Uri(
                    uri.as_utf8_str()
                        .ok_or_else(|| "video URI must be UTF-8".to_owned())?
                        .to_owned(),
                ),
            };
            Ok(VideoOpenRequest {
                source,
                loop_mode: LoopMode::from_legacy(request.loop_count)
                    .map_err(|error| error.to_string())?,
                initial_playback: if request.autoplay {
                    InitialPlayback::Playing
                } else {
                    InitialPlayback::Paused
                },
            })
        }

        /// Stable identities for declarative video specs.
        ///
        /// This deliberately is not an eviction cache. A visible frame may refer to
        /// any number of these ids, and the evaluator does not receive an accepted-
        /// presentation lifetime with which it could prove an id dead. Native surface
        /// pressure is bounded in `neomacs-video`; destroying a session requires an
        /// explicit owner/lifetime signal rather than guessing from insertion order.
        #[derive(Default)]
        pub(super) struct ResolvedVideoRegistry {
            entries: HashMap<VideoResolveRequest, ResolvedVideo>,
        }

        impl ResolvedVideoRegistry {
            pub(super) fn get(&self, request: &VideoResolveRequest) -> Option<ResolvedVideo> {
                self.entries.get(request).cloned()
            }

            pub(super) fn insert(&mut self, request: VideoResolveRequest, resolved: ResolvedVideo) {
                self.entries.insert(request, resolved);
            }

            #[cfg(test)]
            pub(super) fn len(&self) -> usize {
                self.entries.len()
            }
        }

        #[derive(Default)]
        pub(super) struct VideoHostState {
            resolved_videos: Mutex<ResolvedVideoRegistry>,
        }

        impl VideoHostState {
            pub(super) fn request_video(
                &self,
                request: VideoResolveRequest,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<Option<ResolvedVideo>, String> {
                {
                    let cache = match self.resolved_videos.lock() {
                        Ok(cache) => cache,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    if let Some(video) = cache.get(&request) {
                        return Ok(Some(video));
                    }
                }

                let video_id = next_host_video_id();
                let open = video_open_request(&request)?;
                send(
                    RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
                        id: video_id,
                        request: open,
                    })),
                    "failed to queue video create",
                )?;

                let resolved = ResolvedVideo { video_id };
                match self.resolved_videos.lock() {
                    Ok(mut cache) => cache.insert(request, resolved.clone()),
                    Err(poisoned) => poisoned.into_inner().insert(request, resolved.clone()),
                }
                Ok(Some(resolved))
            }

            pub(super) fn create_video(
                &self,
                request: VideoOpenRequest,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoId, String> {
                let id = next_host_video_id();
                send(
                    RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Open {
                        id,
                        request,
                    })),
                    "failed to queue video open",
                )?;
                Ok(id)
            }

            pub(super) fn control_video(
                &self,
                id: VideoId,
                action: PlaybackAction,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<(), String> {
                send(
                    RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Control {
                        id,
                        action,
                    })),
                    "failed to queue video control",
                )
            }

            pub(super) fn destroy_video(
                &self,
                id: VideoId,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<(), String> {
                send(
                    RenderCommand::Asset(AssetCommand::Video(VideoSessionCommand::Close { id })),
                    "failed to queue video close",
                )
            }

            pub(super) fn video_diagnostics(
                &self,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoDiagnostics, String> {
                let (reply, received) = crossbeam_channel::bounded(1);
                send(
                    RenderCommand::Asset(AssetCommand::Video(
                        VideoSessionCommand::Diagnostics { reply },
                    )),
                    "failed to request video diagnostics",
                )?;
                received
                    .recv_timeout(VIDEO_DIAGNOSTICS_REPLY_TIMEOUT)
                    .map_err(|error| format!("video diagnostics reply failed: {error}"))?
            }

            pub(super) fn begin_video_measurement_epoch(
                &self,
                send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoDiagnostics, String> {
                let (reply, received) = crossbeam_channel::bounded(1);
                send(
                    RenderCommand::Asset(AssetCommand::Video(
                        VideoSessionCommand::BeginMeasurementEpoch { reply },
                    )),
                    "failed to begin video measurement epoch",
                )?;
                received
                    .recv_timeout(VIDEO_DIAGNOSTICS_REPLY_TIMEOUT)
                    .map_err(|error| format!("video measurement epoch reply failed: {error}"))?
            }
        }
    }
    _ => {
        #[derive(Default)]
        pub(super) struct VideoHostState;

        impl VideoHostState {
            pub(super) fn request_video(
                &self,
                _request: VideoResolveRequest,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<Option<ResolvedVideo>, String> {
                Ok(None)
            }

            pub(super) fn create_video(
                &self,
                _request: VideoOpenRequest,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoId, String> {
                Err("native video support is not compiled into this Neomacs build".to_owned())
            }

            pub(super) fn control_video(
                &self,
                _id: VideoId,
                _action: PlaybackAction,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<(), String> {
                Err("native video support is not compiled into this Neomacs build".to_owned())
            }

            pub(super) fn destroy_video(
                &self,
                _id: VideoId,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<(), String> {
                Ok(())
            }

            pub(super) fn video_diagnostics(
                &self,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoDiagnostics, String> {
                Err("native video support is not compiled into this Neomacs build".to_owned())
            }

            pub(super) fn begin_video_measurement_epoch(
                &self,
                _send: impl FnOnce(RenderCommand, &'static str) -> Result<(), String>,
            ) -> Result<VideoDiagnostics, String> {
                Err("native video support is not compiled into this Neomacs build".to_owned())
            }
        }
    }
}
