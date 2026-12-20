//! The local recording library works while the deck and service are offline.
use crate::shell::{Screen, Sheet, Shell};
use crate::style::palette;
use crate::ui::{self, Btn};
use deck_client::recording_library::{self as store, ExportKind, Item};
use gpui::{
    div, prelude::*, px, AnyElement, ClipboardItem, Context, Div, Entity, SharedString,
    Subscription, Window,
};
use gpui_component::{
    h_flex,
    input::{InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
};

fn directory() -> io::Result<PathBuf> {
    let root = match std::env::var_os("DECKD_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let base = directories::BaseDirs::new()
                .ok_or_else(|| io::Error::other("Local data directory is unavailable"))?;
            base.data_local_dir().join("OpenWalkieTalkie")
        }
    };
    Ok(root.join("recordings"))
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use macos::{open_transcript, Player};
#[cfg(windows)]
use windows::{open_transcript, Player};

#[derive(Clone, Copy, Eq, PartialEq)]
enum Sort {
    Date,
    Title,
    Duration,
}

fn clock(seconds: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn timestamp(item: &Item) -> String {
    chrono::DateTime::<chrono::Local>::from(item.timestamp)
        .format("%Y-%m-%d %H:%M:%S")
        .to_string()
}

pub(crate) struct Library {
    rows: Vec<Item>,
    selected: Option<String>,
    search: Entity<InputState>,
    name: Entity<InputState>,
    seek: Entity<SliderState>,
    sort: Sort,
    descending: bool,
    renaming: bool,
    player: Option<Player>,
    transcribing: Option<String>,
    exporting: Option<String>,
    notice: String,
    transcript: Option<(String, bool)>,
}

impl Library {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<Shell>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx));
        let name = cx.new(|cx| InputState::new(window, cx));
        let seek = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.00001));
        subscriptions.push(cx.subscribe_in(&search, window, |_, _, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));
        subscriptions.push(cx.subscribe_in(&name, window, |this, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) && this.recordings.renaming {
                this.rename_recording(cx);
            }
        }));
        subscriptions.push(cx.subscribe_in(&seek, window, |this, _, event, _, cx| {
            let SliderEvent::Change(value) = event;
            let result = this.recordings.player().and_then(|p| p.seek(value.end()));
            if let Err(e) = result {
                this.recordings.notice = e.to_string();
            }
            cx.notify();
        }));
        Self {
            rows: vec![],
            selected: None,
            search,
            name,
            seek,
            sort: Sort::Date,
            descending: true,
            renaming: false,
            player: None,
            transcribing: None,
            exporting: None,
            notice: String::new(),
            transcript: None,
        }
    }

    pub(crate) fn refresh(&mut self) {
        match directory().and_then(|dir| store::list(&dir)) {
            Ok(rows) => {
                self.rows = rows;
                if self.selected.is_some()
                    && !self
                        .rows
                        .iter()
                        .any(|r| self.selected.as_ref() == Some(&r.id))
                {
                    self.selected = None;
                    self.player = None;
                    self.renaming = false;
                    self.transcript = None;
                }
            }
            Err(e) => self.notice = e.to_string(),
        }
    }

    fn player(&mut self) -> io::Result<&mut Player> {
        if self.player.is_none() {
            let id = self
                .selected
                .as_ref()
                .ok_or_else(|| io::Error::other("Select a recording"))?;
            self.player = Some(Player::open(id)?);
        }
        Ok(self.player.as_mut().unwrap())
    }

    fn visible(&self, query: &str) -> Vec<&Item> {
        let query = query.trim().to_lowercase();
        let mut items: Vec<_> = self
            .rows
            .iter()
            .filter(|r| {
                query.is_empty()
                    || r.title.to_lowercase().contains(&query)
                    || r.id.to_lowercase().contains(&query)
                    || timestamp(r).contains(&query)
            })
            .collect();
        items.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Date => a.timestamp.cmp(&b.timestamp),
                Sort::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                Sort::Duration => a.seconds.cmp(&b.seconds),
            }
            .then_with(|| a.id.cmp(&b.id));
            if self.descending {
                order.reverse()
            } else {
                order
            }
        });
        items
    }
}

impl Shell {
    pub(crate) fn tick_recordings(
        &mut self,
        beat: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = &mut self.recordings;
        if self.screen != Screen::Recordings {
            if library.player.take().is_some() {
                library.seek.update(cx, |s, cx| s.set_value(0., window, cx));
            }
            return;
        }
        if beat.is_multiple_of(3) {
            library.refresh();
            cx.notify();
        }
        if let Some(p) = library.player.as_mut().filter(|p| p.playing) {
            match p.progress() {
                Ok(Some(position)) => {
                    p.position = position;
                    let fraction =
                        (position as f64 / p.duration.max(1) as f64).clamp(0., 1.) as f32;
                    library
                        .seek
                        .update(cx, |s, cx| s.set_value(fraction, window, cx));
                }
                end => {
                    if let Err(error) = end {
                        library.notice = error.to_string();
                    }
                    library.player = None;
                    library.seek.update(cx, |s, cx| s.set_value(0., window, cx));
                }
            }
            cx.notify();
        }
    }

    fn select_recording(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let l = &mut self.recordings;
        l.player = None;
        l.renaming = false;
        l.transcript = None;
        l.notice.clear();
        l.seek.update(cx, |s, cx| s.set_value(0., window, cx));
        l.selected = if l.selected.as_ref() == Some(&id) {
            None
        } else {
            Some(id)
        };
        cx.notify();
    }

    fn rename_recording(&mut self, cx: &mut Context<Self>) {
        let l = &mut self.recordings;
        let Some(id) = &l.selected else { return };
        let result = directory().and_then(|dir| store::rename(&dir, id, &l.name.read(cx).value()));
        match result {
            Ok(()) => {
                l.notice.clear();
                l.renaming = false;
                l.refresh();
            }
            Err(e) => l.notice = e.to_string(),
        }
        cx.notify();
    }

    fn ask_delete_recording(
        &mut self,
        id: String,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sheet = Sheet {
            title: self.fmt("Delete “{0}”?", &[title]),
            body: self.fmt(
                "This removes the audio and its transcript. File: {0}",
                &[&id],
            ),
            confirm: self.tr("Delete").to_owned(),
            danger: true,
        };
        self.ask_first(sheet, window, cx, move |this, _, cx| {
            let l = &mut this.recordings;
            match directory().and_then(|dir| store::delete(&dir, &id)) {
                Ok(()) => l.notice = "Recording deleted".into(),
                Err(e) => l.notice = e.to_string(),
            }
            l.refresh();
            cx.notify();
        });
    }

    fn transcribe_recording(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let l = &mut self.recordings;
        if l.transcribing.is_some() {
            return;
        }
        let Some(exe) = crate::app::deckd_path() else {
            l.notice = "Cannot find deckd beside the App".into();
            cx.notify();
            return;
        };
        l.transcribing = Some(id.clone());
        l.notice.clear();
        let job = cx.background_spawn(async move {
            let mut command = Command::new(exe);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000);
            }
            let output = command.args(["recording-transcribe", &id]).output()?;
            if !output.status.success() {
                return Err(io::Error::other(
                    String::from_utf8_lossy(&output.stderr)
                        .lines()
                        .last()
                        .map(|line| line.strip_prefix("deckd: ").unwrap_or(line))
                        .unwrap_or("Transcription failed")
                        .to_owned(),
                ));
            }
            Ok(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            this.update_in(cx, |this, _, cx| {
                let l = &mut this.recordings;
                let id = l.transcribing.take();
                l.refresh();
                if l.selected == id {
                    l.transcript = None;
                    // The row and its detail already show persisted outcomes.
                    // Report a launcher error here only if the worker left no result.
                    let stored_error = l
                        .rows
                        .iter()
                        .any(|row| Some(&row.id) == id.as_ref() && row.failure.is_some());
                    l.notice = result
                        .err()
                        .filter(|_| !stored_error)
                        .map(|e| e.to_string())
                        .unwrap_or_default();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn export_recording(
        &mut self,
        id: String,
        kind: ExportKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let extension = match kind {
            ExportKind::Audio => "wav",
            ExportKind::Transcript => "txt",
        };
        let file = Path::new(&id).with_extension(extension);
        let start = directories::BaseDirs::new()
            .map(|base| base.home_dir().to_path_buf())
            .unwrap_or_default();
        let prompt = cx.prompt_for_new_path(&start, file.file_name().and_then(|f| f.to_str()));
        self.recordings.exporting = Some(id.clone());
        self.recordings.notice.clear();
        cx.spawn_in(window, async move |this, cx| {
            let result = match prompt.await {
                Ok(Ok(Some(dest))) => {
                    cx.background_spawn(async move {
                        store::export(&directory()?, &id, kind, &dest)?;
                        Ok(Some(dest))
                    })
                    .await
                }
                Ok(Ok(None)) => Ok(None),
                Ok(Err(e)) => Err(io::Error::other(e.to_string())),
                Err(e) => Err(io::Error::other(e.to_string())),
            };
            this.update_in(cx, |this, _, cx| {
                let notice = match result {
                    Ok(Some(dest)) => this.fmt("Exported to {0}", &[&dest.display().to_string()]),
                    Ok(None) => String::new(),
                    Err(e) => e.to_string(),
                };
                let l = &mut this.recordings;
                l.exporting = None;
                l.notice = notice;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn read_recording_text(&mut self, id: &str, copy: bool, cx: &mut Context<Self>) {
        let l = &mut self.recordings;
        const COPY_LIMIT: usize = 8 * 1024 * 1024;
        const PREVIEW_BYTES: usize = 4800;
        let limit = if copy { COPY_LIMIT } else { PREVIEW_BYTES };
        let result = (|| {
            let file = fs::File::open(store::transcript_path(&directory()?, id)?)?;
            let mut bytes = Vec::new();
            file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
            if copy && bytes.len() > limit {
                return Err(io::Error::other(
                    "Transcript exceeds the clipboard limit. Use Export text.",
                ));
            }
            let cut = bytes.len() > limit;
            bytes.truncate(limit);
            if copy {
                return Ok((String::from_utf8(bytes).map_err(io::Error::other)?, false));
            }
            let text = String::from_utf8_lossy(&bytes);
            let preview: String = text.chars().take(1200).collect();
            let truncated = cut || preview.len() < text.len();
            Ok((preview, truncated))
        })();
        match result {
            Ok((text, _)) if copy => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                l.notice = "Transcript copied".into();
            }
            Ok(text) => {
                l.transcript = Some(text);
                l.notice.clear();
            }
            Err(e) => l.notice = e.to_string(),
        }
        cx.notify();
    }

    pub(crate) fn render_recordings(&self, cx: &Context<Self>) -> AnyElement {
        let p = *palette(cx);
        let l = &self.recordings;
        let mut sorts = h_flex()
            .gap(px(6.))
            .child(ui::label(self.tr("Sort by"), &p));
        for (index, (sort, label)) in [
            (Sort::Date, "Recording date"),
            (Sort::Title, "Recording name"),
            (Sort::Duration, "Duration"),
        ]
        .into_iter()
        .enumerate()
        {
            let active = l.sort == sort;
            let mut label = self.tr(label).to_owned();
            if active {
                label.push_str(if l.descending { " ↓" } else { " ↑" });
            }
            let btn = Btn::new(("rec-sort", index), label).on_click(cx.listener(
                move |this, _, _, cx| {
                    let l = &mut this.recordings;
                    l.descending = if l.sort == sort {
                        !l.descending
                    } else {
                        sort != Sort::Title
                    };
                    l.sort = sort;
                    cx.notify();
                },
            ));
            sorts = sorts.child(if active { btn.primary() } else { btn });
        }
        let mut body = v_flex().gap(px(12.)).child(ui::Header::new(self.tr("Recordings"),
            self.tr("On the deck, open Recording. Tap once to start and again to stop. Each recording can last up to 24 hours.")))
            .child(v_flex().gap(px(6.)).child(ui::label(self.tr("Search by name, date or file"),&p)).child(ui::field(&l.search,&p)))
            .child(sorts);
        if !l.notice.is_empty() {
            body = body.child(ui::hint(self.tr(&l.notice).to_owned(), &p));
        }
        let visible = l.visible(&l.search.read(cx).value());
        if visible.is_empty() {
            body = body.child(ui::hint(
                self.tr(if l.rows.is_empty() {
                    "Saved recordings appear here."
                } else {
                    "No matching recordings."
                }),
                &p,
            ));
        }
        let mut names = HashMap::new();
        for item in &l.rows {
            *names.entry(item.title.as_str()).or_insert(0usize) += 1;
        }
        for item in visible {
            let id = item.id.clone();
            let selected = l.selected.as_ref() == Some(&id);
            let transcribing = l.transcribing.as_ref() == Some(&id) || item.transcribing;
            let status = if transcribing {
                "Transcribing locally…"
            } else if item.busy && !(selected && l.player.is_some()) {
                "In use"
            } else if item.failure.is_some() {
                "Transcription failed"
            } else if item.has_text {
                "Transcript saved"
            } else {
                "Not transcribed"
            };
            let caption = format!(
                "{}   ·   {}   ·   {}{}",
                timestamp(item),
                clock(item.seconds),
                self.tr(status),
                if item.interrupted {
                    format!("   ·   {}", self.tr("Interrupted"))
                } else {
                    String::new()
                }
            );
            let title = if names[item.title.as_str()] > 1 {
                format!("{}  ·  {}", item.title, id)
            } else {
                item.title.clone()
            };
            let row = ui::Row::new()
                .title(title)
                .sub(caption)
                .right(ui::label(if selected { "▴" } else { "▾" }, &p))
                .on_click(
                    SharedString::from(format!("rec-row-{id}")),
                    cx.listener(move |this, _, window, cx| {
                        this.select_recording(id.clone(), window, cx)
                    }),
                );
            let mut content = vec![row.into_any_element()];
            if selected {
                content.push(
                    self.recording_controls(item, transcribing, cx)
                        .into_any_element(),
                );
            }
            body = body.child(ui::card(content, &p));
        }
        ui::page("recordings", &self.page_scroll, self.content_width, body).into_any_element()
    }

    fn recording_controls(&self, item: &Item, transcribing: bool, cx: &Context<Self>) -> Div {
        let p = *palette(cx);
        let l = &self.recordings;
        let id = &item.id;
        let reading = l.player.is_some();
        let writing = transcribing || (item.busy && !reading);
        let protected = writing || reading || l.exporting.as_ref() == Some(id);
        let playing = l.player.as_ref().is_some_and(|p| p.playing);
        let mut detail = v_flex()
            .p(px(14.))
            .gap(px(10.))
            .child(ui::hint(id.clone(), &p));
        let play = Btn::new("rec-play", self.tr(if playing { "Pause" } else { "Play" }))
            .primary()
            .disabled(writing)
            .on_click(cx.listener(|this, _, _, cx| {
                let l = &mut this.recordings;
                match l.player().and_then(Player::toggle) {
                    Ok(()) => l.notice.clear(),
                    Err(e) => {
                        l.player = None;
                        l.notice = e.to_string();
                    }
                }
                cx.notify();
            }));
        let stop = Btn::new("rec-stop", self.tr("Stop"))
            .disabled(!reading)
            .on_click(cx.listener(|this, _, window, cx| {
                let l = &mut this.recordings;
                l.player = None;
                l.seek.update(cx, |s, cx| s.set_value(0., window, cx));
                l.refresh();
                cx.notify();
            }));
        let elapsed = l
            .player
            .as_ref()
            .map(|p| p.position / 1000)
            .unwrap_or_default();
        let mut playback = h_flex().gap(px(8.)).child(play).child(stop).child(ui::mono(
            format!("{} / {}", clock(elapsed), clock(item.seconds)),
            p.text2,
        ));
        if !writing {
            playback = playback.child(div().flex_1().min_w_0().child(Slider::new(&l.seek)));
        }
        detail = detail.child(playback);
        let mut transcript = h_flex().gap(px(6.)).flex_wrap();
        let key = id.clone();
        transcript = transcript.child(
            Btn::new(
                "rec-transcribe",
                self.tr(if transcribing {
                    "Transcribing locally…"
                } else if item.failure.is_some() || item.has_text {
                    "Retry transcription"
                } else {
                    "Transcribe"
                }),
            )
            .disabled(protected || l.transcribing.is_some())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.transcribe_recording(key.clone(), window, cx)
            })),
        );
        if let Some(error) = item.failure.as_deref().filter(|_| !writing) {
            detail = detail.child(ui::hint(
                self.fmt("Transcription failed: {0}", &[self.tr(error)]),
                &p,
            ));
        }
        if item.has_text {
            let key = id.clone();
            transcript =
                transcript.child(Btn::new("rec-view", self.tr("Open transcript")).on_click(
                    cx.listener(move |this, _, _, cx| this.read_recording_text(&key, false, cx)),
                ));
            let key = id.clone();
            transcript =
                transcript.child(Btn::new("rec-copy", self.tr("Copy transcript")).on_click(
                    cx.listener(move |this, _, _, cx| this.read_recording_text(&key, true, cx)),
                ));
        }
        detail = detail.child(transcript);
        if let Some((preview, truncated)) = &l.transcript {
            detail = detail.child(ui::code_block(preview.clone(), &p));
            if *truncated {
                let key = id.clone();
                detail = detail.child(
                    Btn::new("rec-read-full", self.tr("Open full text")).on_click(cx.listener(
                        move |this, _, _, cx| {
                            match directory()
                                .and_then(|dir| store::transcript_path(&dir, &key))
                                .and_then(|path| open_transcript(&path))
                            {
                                Ok(()) => (),
                                Err(e) => this.recordings.notice = e.to_string(),
                            }
                            cx.notify();
                        },
                    )),
                );
            }
        }
        let key = id.clone();
        let mut files = h_flex().gap(px(6.)).flex_wrap().child(
            Btn::new("rec-wav", self.tr("Export WAV"))
                .disabled(writing || l.exporting.is_some())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.export_recording(key.clone(), ExportKind::Audio, window, cx)
                })),
        );
        let key = id.clone();
        files = files.child(
            Btn::new("rec-text", self.tr("Export text"))
                .disabled(writing || !item.has_text || l.exporting.is_some())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.export_recording(key.clone(), ExportKind::Transcript, window, cx)
                })),
        );
        let title = item.title.clone();
        files = files.child(
            Btn::new("rec-rename", self.tr("Rename recording"))
                .disabled(protected || l.renaming)
                .on_click(cx.listener(move |this, _, window, cx| {
                    let l = &mut this.recordings;
                    l.renaming = true;
                    l.name.update(cx, |field, cx| {
                        field.set_value(title.clone(), window, cx);
                        field.focus(window, cx);
                    });
                    cx.notify();
                })),
        );
        let (key, title) = (id.clone(), item.title.clone());
        files = files.child(
            Btn::new("rec-delete", self.tr("Delete"))
                .danger()
                .disabled(protected)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.ask_delete_recording(key.clone(), &title, window, cx)
                })),
        );
        detail = detail.child(files);
        if l.renaming {
            detail =
                detail.child(
                    h_flex()
                        .gap(px(6.))
                        .child(div().flex_1().min_w_0().child(ui::field(&l.name, &p)))
                        .child(
                            Btn::new("rec-save", self.tr("Save name"))
                                .primary()
                                .disabled(protected)
                                .on_click(cx.listener(|this, _, _, cx| this.rename_recording(cx))),
                        )
                        .child(Btn::new("rec-cancel-name", self.tr("Cancel")).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.recordings.renaming = false;
                                cx.notify();
                            }),
                        )),
                );
        }
        detail
    }
}
