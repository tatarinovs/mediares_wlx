use std::path::Path;
use std::sync::{Arc, Mutex};

use mediares_core::mf_init::open_shared_stream;
use windows::core::{implement, Interface, Ref, BOOL, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFGetService, IMFMediaEngine, IMFTimedText, IMFTimedTextCue,
    IMFTimedTextNotify, IMFTimedTextNotify_Impl, MF_BYTESTREAM_ORIGIN_NAME,
    MF_MEDIA_ENGINE_TIMEDTEXT, MF_TIMED_TEXT_CUE_EVENT, MF_TIMED_TEXT_CUE_EVENT_ACTIVE,
    MF_TIMED_TEXT_CUE_EVENT_CLEAR, MF_TIMED_TEXT_CUE_EVENT_INACTIVE, MF_TIMED_TEXT_ERROR_CODE,
    MF_TIMED_TEXT_TRACK_KIND_SUBTITLES, MF_TIMED_TEXT_TRACK_READY_STATE_ERROR,
};
use windows::Win32::System::Com::CoTaskMemFree;

use super::SubtitleTrack;
use crate::media_events::{Events, SUBTITLE_TRACKS_CHANGED};

#[derive(Default)]
pub(super) struct Cues {
    active: Vec<(u32, u32, String)>,
    picture: Option<Arc<str>>,
}

impl Cues {
    fn update(&mut self) {
        self.picture = (!self.active.is_empty()).then(|| {
            self.active
                .iter()
                .map(|(_, _, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        });
    }

    fn remove_track(&mut self, track_id: u32) {
        self.active.retain(|(track, _, _)| *track != track_id);
        self.update();
    }

    pub(super) fn picture(&self) -> Option<Arc<str>> {
        self.picture.clone()
    }
}

#[implement(IMFTimedTextNotify)]
struct Notify {
    cues: Arc<Mutex<Cues>>,
    events: Events,
}

impl Notify {
    fn tracks_changed(&self) {
        self.events
            .post(self.events.token(), SUBTITLE_TRACKS_CHANGED, 0);
    }
}

impl IMFTimedTextNotify_Impl for Notify_Impl {
    fn TrackAdded(&self, _: u32) {
        self.tracks_changed();
    }

    fn TrackRemoved(&self, id: u32) {
        self.TrackSelected(id, BOOL(0));
    }

    fn TrackSelected(&self, id: u32, selected: BOOL) {
        if !selected.as_bool() {
            self.cues
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove_track(id);
        }
        self.tracks_changed();
    }

    fn TrackReadyStateChanged(&self, _: u32) {
        self.tracks_changed();
    }

    fn Error(&self, _: MF_TIMED_TEXT_ERROR_CODE, _: HRESULT, _: u32) {
        self.tracks_changed();
    }

    fn Cue(&self, event: MF_TIMED_TEXT_CUE_EVENT, _: f64, cue: Ref<IMFTimedTextCue>) {
        if event == MF_TIMED_TEXT_CUE_EVENT_CLEAR {
            self.Reset();
        } else if let Some(cue) = cue.as_ref() {
            // Read the COM object before taking the lock used by the render thread.
            let (track, id) = unsafe { (cue.GetTrackId(), cue.GetId()) };
            let text = (event == MF_TIMED_TEXT_CUE_EVENT_ACTIVE).then(|| unsafe { cue_text(cue) });
            let mut cues = self.cues.lock().unwrap_or_else(|e| e.into_inner());
            cues.active.retain(|(t, i, _)| (*t, *i) != (track, id));
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                cues.active.push((track, id, text));
            }
            cues.update();
        } else if event == MF_TIMED_TEXT_CUE_EVENT_INACTIVE {
            self.Reset();
        }
    }

    fn Reset(&self) {
        *self.cues.lock().unwrap_or_else(|e| e.into_inner()) = Cues::default();
    }
}

unsafe fn take_string(value: PWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let text = value.to_string().ok();
    CoTaskMemFree(Some(value.0.cast()));
    text
}

unsafe fn cue_text(cue: &IMFTimedTextCue) -> String {
    (0..cue.GetLineCount())
        .filter_map(|index| take_string(cue.GetLine(index).ok()?.GetText().ok()?))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) struct Subtitles {
    timed: IMFTimedText,
    pub(super) cues: Arc<Mutex<Cues>>,
}

impl Subtitles {
    pub(super) unsafe fn new(engine: &IMFMediaEngine, events: &Events) -> Option<Self> {
        let timed: IMFTimedText = engine
            .cast::<IMFGetService>()
            .ok()?
            .GetService(&MF_MEDIA_ENGINE_TIMEDTEXT)
            .ok()?;
        let cues = Arc::new(Mutex::new(Cues::default()));
        let notify: IMFTimedTextNotify = Notify {
            cues: cues.clone(),
            events: events.clone(),
        }
        .into();
        timed.RegisterNotifications(&notify).ok()?;
        let _ = timed.SetInBandEnabled(true);
        Some(Self { timed, cues })
    }

    pub(super) unsafe fn add_sidecars(&self, video: &Path) {
        for extension in ["srt", "vtt"] {
            let path = video.with_extension(extension);
            let Ok(stream) = open_shared_stream(&path) else {
                continue;
            };
            let Ok(attributes) = stream.cast::<IMFAttributes>() else {
                continue;
            };
            // The parser uses the original filename to identify the format of a byte stream.
            if attributes
                .SetString(&MF_BYTESTREAM_ORIGIN_NAME, &HSTRING::from(path.as_path()))
                .is_err()
            {
                continue;
            }
            let label = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let _ = self.timed.AddDataSource(
                &stream,
                &HSTRING::from(label.as_ref()),
                PCWSTR::null(),
                MF_TIMED_TEXT_TRACK_KIND_SUBTITLES,
                false,
            );
        }
    }

    pub(super) unsafe fn tracks(&self) -> Vec<SubtitleTrack> {
        let Ok(tracks) = self.timed.GetTextTracks() else {
            return Vec::new();
        };
        (0..tracks.GetLength())
            .filter_map(|index| tracks.GetTrack(index).ok())
            .filter(|track| track.GetReadyState() != MF_TIMED_TEXT_TRACK_READY_STATE_ERROR)
            .enumerate()
            .map(|(index, track)| {
                let label = track.GetLabel().ok().and_then(|label| take_string(label));
                let lang = track.GetLanguage().ok().and_then(|lang| take_string(lang));
                SubtitleTrack::new(
                    index,
                    i64::from(track.GetId()),
                    label.as_deref(),
                    lang.as_deref(),
                    track.IsActive().as_bool(),
                )
            })
            .collect()
    }

    pub(super) unsafe fn select(&self, id: Option<i64>) {
        let tracks = self.tracks();
        if let Some(id) = id {
            let Some(track) = tracks.iter().find(|t| t.id == id) else {
                return;
            };
            if !track.selected && self.timed.SelectTrack(id as u32, true).is_err() {
                return;
            }
        }
        for track in tracks
            .into_iter()
            .filter(|t| t.selected && Some(t.id) != id)
        {
            if self.timed.SelectTrack(track.id as u32, false).is_ok() {
                self.cues
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove_track(track.id as u32);
            }
        }
    }
}

impl Drop for Subtitles {
    fn drop(&mut self) {
        unsafe {
            let _ = self.timed.RegisterNotifications(None);
        }
    }
}
