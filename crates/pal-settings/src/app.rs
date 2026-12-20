//! The libcosmic application: nav bar pages over the [`Form`] view-model.
//!
//! Saving writes `config.toml` with `pal_config::Config::save` and then asks the daemon to
//! `reload_config` over IPC. Daemon calls use the blocking `pal-ipc` client on tokio's
//! blocking pool, so a hung daemon never freezes the window.

use std::path::PathBuf;
use std::time::Duration;

use cosmic::app::{Core, Task};
use cosmic::iced::{Alignment, Length, Subscription};
use cosmic::widget::{self, nav_bar, settings};
use cosmic::{ApplicationExt as _, Element, executor};
use pal_config::{Colour, Config, Shape};
use pal_ipc::{Command, ModelChoice, Response, SPEAKER_PHRASES, SpeakerReport, State, client};

use crate::model::{
    self, DEFAULT_EXPORT, EOS_MAX_MS, EOS_MIN_MS, EOS_STEP_MS, Form, LANGUAGES, MemoryView,
    STT_ENV, TALK_COMMAND, TTS_ENV, WorkerInfo,
};
use crate::preview;

/// How often the daemon status is refreshed.
const STATUS_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Appearance,
    Voice,
    Pando,
    Context,
    Agent,
    Speaker,
    Presentation,
    Memory,
    Hotkey,
    About,
}

impl Page {
    const ALL: [Page; 10] = [
        Page::Appearance,
        Page::Voice,
        Page::Pando,
        Page::Context,
        Page::Agent,
        Page::Speaker,
        Page::Presentation,
        Page::Memory,
        Page::Hotkey,
        Page::About,
    ];

    fn title(self) -> &'static str {
        match self {
            Page::Appearance => "Appearance",
            Page::Voice => "Voice",
            Page::Pando => "Pando",
            Page::Context => "Context",
            Page::Agent => "Agent",
            Page::Speaker => "Voice profile",
            Page::Presentation => "Presentation",
            Page::Memory => "Memory",
            Page::Hotkey => "Hotkey",
            Page::About => "About",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Page::Appearance => "preferences-desktop-appearance-symbolic",
            Page::Voice => "audio-input-microphone-symbolic",
            Page::Pando => "network-server-symbolic",
            Page::Context => "view-reveal-symbolic",
            Page::Agent => "system-run-symbolic",
            Page::Speaker => "avatar-default-symbolic",
            Page::Presentation => "x-office-presentation-symbolic",
            Page::Memory => "drive-harddisk-symbolic",
            Page::Hotkey => "input-keyboard-symbolic",
            Page::About => "help-about-symbolic",
        }
    }
}

/// What `main` hands to the app.
#[derive(Debug, Clone)]
pub struct Flags {
    pub config: Config,
    pub config_path: PathBuf,
    /// Set when the file could not be read (defaults are shown; saving overwrites it).
    pub load_error: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Message {
    Colour(Colour),
    Shape(Shape),
    Size(f64),
    Voice(usize),
    Speaker(usize),
    Language(usize),
    EndOfSpeech(f64),
    AssistantName(String),
    WakeEnabled(bool),
    WakePhrases(String),
    FollowUp(f64),
    /// Row of the folder selector: 0 = none, then the listed folders.
    Folder(usize),
    FolderName(String),
    FolderPath(String),
    BrowseFolder,
    /// `None` = the chooser was cancelled.
    Browsed(Result<Option<PathBuf>, String>),
    AddFolder,
    RemoveFolder(usize),
    Endpoint(String),
    Model(String),
    RefreshModels,
    PandoModels(Result<Vec<ModelChoice>, String>),
    PickModel(String),
    ModelSearch(String),
    SendTitle(bool),
    NewApp(String),
    AddApp,
    RemoveApp(usize),
    LogUtterances(bool),
    AgentEnabled(bool),
    AgentClick(bool),
    ConfirmPhrase(String),
    Challenge(bool),
    /// Presentation mode on/off right now (IPC, not saved).
    PresentationNow(bool),
    NewPresentationApp(String),
    AddPresentationApp,
    RemovePresentationApp(usize),
    SpeakerCheck(bool),
    SpeakerMinScore(f64),
    /// A `speaker` IPC operation.
    SpeakerOp(&'static str),
    SpeakerAnswer(&'static str, Result<SpeakerReport, String>),
    EnrolStart,
    EnrolCancel,
    Save,
    Revert,
    Saved(Result<String, String>),
    RefreshStatus,
    Status(Result<Box<State>, String>),
    RefreshMemory,
    Memory(Result<String, String>),
    Forget(i64),
    Forgot(Result<String, String>),
    ExportPath(String),
    Export,
    Exported(Result<String, String>),
    CopyCommand,
}

pub struct App {
    core: Core,
    nav: nav_bar::Model,
    config_path: PathBuf,
    /// What is on disk (last load or save).
    saved: Config,
    form: Form,
    preview: widget::image::Handle,
    models_dir: PathBuf,
    voices: Vec<String>,
    /// Voices inside the selected model (`[voice] speaker`).
    speakers: Vec<String>,
    stt: WorkerInfo,
    tts: WorkerInfo,
    status: Result<Box<State>, String>,
    memory: Option<Result<MemoryView, String>>,
    /// Pando's chat models (`pando_models` over IPC); `None` while loading.
    pando_models: Option<Result<Vec<ModelChoice>, String>>,
    model_search: String,
    folder_name: String,
    folder_path: String,
    new_app: String,
    new_presentation_app: String,
    /// Last `speaker status` (or why it failed).
    speaker: Option<Result<SpeakerReport, String>>,
    /// Phrase being recorded while enrolling.
    enrol_step: Option<usize>,
    /// A sample is being recorded or an operation is running.
    speaker_busy: bool,
    /// Result of the last operation.
    speaker_note: String,
    export_path: String,
    /// Result of the last action (save, forget, export, copy).
    notice: Option<String>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("config_path", &self.config_path)
            .field("form", &self.form)
            .finish_non_exhaustive()
    }
}

/// Runs a blocking call on tokio's blocking pool and maps its result to a message.
fn blocking<T, F, M>(f: F, map: M) -> Task<Message>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
    M: FnOnce(T) -> Message + Send + 'static,
{
    cosmic::task::future(async move {
        match tokio::task::spawn_blocking(f).await {
            Ok(v) => map(v),
            Err(e) => Message::Saved(Err(format!("background task failed: {e}"))),
        }
    })
}

fn ipc(cmd: Command) -> Result<Response, String> {
    client::send(cmd).map_err(|e| e.to_string())
}

/// `speaker <op>` over IPC on the blocking pool (a sample takes seconds).
fn speaker_op(op: &'static str) -> Task<Message> {
    blocking(
        move || {
            let resp = ipc(Command::Speaker { op: op.to_owned() })?;
            if !resp.ok {
                return Err(resp.error.unwrap_or_else(|| "refused".into()));
            }
            serde_json::from_str::<SpeakerReport>(resp.text.as_deref().unwrap_or_default())
                .map_err(|e| e.to_string())
        },
        move |r| Message::SpeakerAnswer(op, r),
    )
}

fn preview_handle(c: Colour, s: Shape) -> widget::image::Handle {
    let f = preview::render(c, s);
    widget::image::Handle::from_rgba(f.width, f.height, f.rgba)
}

impl App {
    fn refresh_voices(&mut self) {
        self.models_dir = model::models_dir(self.saved.voice.models_dir.as_deref());
        let own = model::own_voices_dir();
        self.voices = model::list_voices(&self.models_dir, own.as_deref(), &self.form.voice);
        self.speakers = model::voice_speakers(&self.form.voice, &self.models_dir, own.as_deref());
        self.stt =
            model::locate_worker_env(self.saved.voice.stt_worker.as_deref(), "pando-stt", STT_ENV);
        self.tts =
            model::locate_worker_env(self.saved.voice.tts_worker.as_deref(), "pando-tts", TTS_ENV);
    }

    fn dirty(&self) -> bool {
        self.form != Form::from_config(&self.saved)
    }

    fn refresh_status() -> Task<Message> {
        blocking(
            || ipc(Command::Status),
            |r| {
                Message::Status(r.and_then(|resp| {
                    resp.state
                        .map(Box::new)
                        .ok_or_else(|| "no state in reply".to_owned())
                }))
            },
        )
    }

    fn refresh_models() -> Task<Message> {
        blocking(pando_models, Message::PandoModels)
    }

    fn refresh_memory() -> Task<Message> {
        blocking(|| memory_op("export", None), Message::Memory)
    }

    /// Adds the typed (or browsed) folder to the list.
    fn add_folder(&mut self) {
        self.notice = match self.form.add_folder(&self.folder_name, &self.folder_path) {
            Ok(()) => {
                self.folder_name.clear();
                self.folder_path.clear();
                None
            }
            Err(e) => Some(format!("Folder not added: {e}")),
        };
    }

    fn save(&mut self) -> Task<Message> {
        if let Ok(text) = std::fs::read_to_string(&self.config_path)
            && let Ok(disk) = Config::parse(&text, &self.config_path)
        {
            self.form.keep_outside_changes(&self.saved, &disk);
        }
        let new = match self.form.apply(&self.saved) {
            Ok(c) => c,
            Err(e) => {
                self.notice = Some(format!("Not saved: {e}"));
                return Task::none();
            }
        };
        if let Err(e) = new.save(&self.config_path) {
            self.notice = Some(format!("Not saved: {e}"));
            return Task::none();
        }
        let restart = model::restart_needed(&self.saved, &new);
        self.saved = new;
        self.form = Form::from_config(&self.saved);
        self.preview = preview_handle(self.form.colour, self.form.shape);
        self.refresh_voices();
        let restart_note = if restart.is_empty() {
            String::new()
        } else {
            format!(
                " Restart the daemon (`pal daemon`) to apply: {}.",
                restart.join(", ")
            )
        };
        blocking(
            || ipc(Command::ReloadConfig),
            move |r| {
                Message::Saved(match r {
                    Ok(resp) => Ok(format!(
                        "Saved. Daemon: {}.{restart_note}",
                        resp.text.unwrap_or_else(|| "reloaded".to_owned())
                    )),
                    Err(e) => Err(format!(
                        "Saved to config.toml; daemon not notified ({e}). It applies at the next start."
                    )),
                })
            },
        )
    }

    // --- pages ------------------------------------------------------------------------------

    fn page_appearance(&self) -> Element<'_, Message> {
        let mut colours = settings::section().title("Colour");
        for c in Colour::ALL {
            colours = colours.add(settings::item::builder(model::colour_label(c)).radio(
                c,
                Some(self.form.colour),
                Message::Colour,
            ));
        }
        let mut shapes = settings::section().title("Shape");
        for s in Shape::ALL {
            shapes = shapes.add(settings::item::builder(model::shape_label(s)).radio(
                s,
                Some(self.form.shape),
                Message::Shape,
            ));
        }
        let side = preview::logical_size() * f32::from(self.form.size) / 100.0;
        let preview = widget::container(
            widget::image(self.preview.clone())
                .width(Length::Fixed(side))
                .height(Length::Fixed(side)),
        )
        .width(Length::Fill)
        .height(Length::Fixed(preview::logical_size()))
        .align_x(Alignment::Center)
        .align_y(Alignment::End);
        let size = settings::section().title("Size").add(settings::item(
            format!("{} % of the full size", self.form.size),
            widget::slider(
                f64::from(pal_config::MIN_SIZE_PERCENT)..=100.0,
                f64::from(self.form.size),
                Message::Size,
            )
            .step(5.0)
            .width(Length::Fixed(220.0)),
        ));
        widget::column::with_children(vec![
            preview.into(),
            shapes.into(),
            colours.into(),
            size.into(),
            widget::text::caption("Shape, colour and size apply live when you save.").into(),
        ])
        .spacing(12)
        .into()
    }

    fn page_voice(&self) -> Element<'_, Message> {
        let workers = settings::section()
            .title("Voice workers (read-only)")
            .add(settings::item(
                "Speech recognition (pando-stt)",
                widget::text::caption(self.stt.label()),
            ))
            .add(settings::item(
                "Speech synthesis (pando-tts)",
                widget::text::caption(self.tts.label()),
            ))
            .add(settings::item(
                "Models directory",
                widget::text::caption(self.models_dir.display().to_string()),
            ));
        let selected_voice = self.voices.iter().position(|v| *v == self.form.voice);
        let mut voices = settings::section().title("Voice");
        if self.voices.is_empty() {
            voices = voices.add(settings::item(
                "No voices",
                widget::text::caption(
                    "no piper-* / kokoro* directories in the models dir, nothing in \
                     ~/.local/share/pando-pal/voices",
                ),
            ));
        }
        for (i, v) in self.voices.iter().enumerate() {
            voices = voices.add(settings::item::builder(v.as_str()).radio(
                i,
                selected_voice,
                Message::Voice,
            ));
        }
        if !self.speakers.is_empty() {
            let selected = self.speakers.iter().position(|s| *s == self.form.speaker);
            voices = voices.add(
                settings::item::builder("Voice of the model")
                    .description("Phonon: a name. Supertonic: 0 to 9.")
                    .control(widget::dropdown(
                        self.speakers.clone(),
                        selected,
                        Message::Speaker,
                    )),
            );
        }
        let selected_lang = LANGUAGES.iter().position(|(c, _)| *c == self.form.language);
        let mut lang = settings::section().title("Language");
        for (i, (code, name)) in LANGUAGES.iter().enumerate() {
            lang = lang.add(settings::item::builder(format!("{name} ({code})")).radio(
                i,
                selected_lang,
                Message::Language,
            ));
        }
        let follow_up = match self.form.follow_up_secs {
            0 => "After an answer, do not wait for a reply".to_owned(),
            n => format!("After an answer, wait {n} s for a reply"),
        };
        let listening = settings::section()
            .title("Listening")
            .add(settings::item(
                "Assistant name",
                widget::text_input(
                    pal_config::DEFAULT_ASSISTANT_NAME,
                    &self.form.assistant_name,
                )
                .on_input(Message::AssistantName)
                .width(Length::Fixed(320.0)),
            ))
            .add(
                settings::item::builder("Start with a phrase")
                    .description(
                        "Keeps the microphone open. What it hears is checked on this computer \
                         and not stored.",
                    )
                    .toggler(self.form.wake_enabled, Message::WakeEnabled),
            )
            .add(settings::item(
                "Phrases (separated by commas)",
                widget::text_input("Hola Pando, Hola Pips", &self.form.wake_phrases)
                    .on_input(Message::WakePhrases)
                    .width(Length::Fixed(320.0)),
            ))
            .add(settings::item(
                format!(
                    "End of speech after {} ms of silence",
                    self.form.end_of_speech_ms
                ),
                widget::slider(
                    EOS_MIN_MS as f64..=EOS_MAX_MS as f64,
                    self.form.end_of_speech_ms as f64,
                    Message::EndOfSpeech,
                )
                .step(EOS_STEP_MS as f64)
                .width(Length::Fixed(220.0)),
            ))
            .add(settings::item(
                follow_up,
                widget::slider(
                    0.0..=pal_config::MAX_FOLLOW_UP_SECS as f64,
                    self.form.follow_up_secs as f64,
                    Message::FollowUp,
                )
                .step(1.0)
                .width(Length::Fixed(220.0)),
            ));
        widget::column::with_children(vec![
            listening.into(),
            voices.into(),
            lang.into(),
            workers.into(),
            restart_hint(
                "\"Listening\" applies live when you save. Voice and language apply after \
                 restarting the daemon (`pal daemon`).",
            ),
        ])
        .spacing(12)
        .into()
    }

    fn page_pando(&self) -> Element<'_, Message> {
        let status = match &self.status {
            Ok(s) => s.pando.clone(),
            Err(e) => e.clone(),
        };
        let conn = settings::section()
            .title("Connection")
            .add(settings::item("Status", widget::text::body(status)))
            .add(settings::item(
                "Endpoint (without a folder)",
                widget::text_input("discovery (instance registry)", &self.form.endpoint)
                    .on_input(Message::Endpoint)
                    .width(Length::Fixed(320.0)),
            ))
            .add(settings::item(
                "Model id",
                widget::text_input("Pando decides", &self.form.model)
                    .on_input(Message::Model)
                    .width(Length::Fixed(320.0)),
            ));
        widget::column::with_children(vec![
            self.folder_picker(),
            conn.into(),
            widget::text::caption(
                "Leave the endpoint empty to find Pando automatically. Leave the model empty to \
                 let Pando pick (its automatic routing can add seconds before the first answer). A new \
                 model is used from the next question on.",
            )
            .into(),
            self.model_picker(),
            widget::text::caption("Everything on this page applies live when you save.").into(),
        ])
        .spacing(12)
        .into()
    }

    /// Selector of the folder `pando serve` runs in, and the list it chooses from.
    fn folder_picker(&self) -> Element<'_, Message> {
        let selected = match &self.form.folder {
            None => Some(0),
            Some(p) => self
                .form
                .folders
                .iter()
                .position(|f| f.path == *p)
                .map(|i| i + 1),
        };
        let mut choose = settings::section().title("Pando folder").add(
            settings::item::builder("None")
                .description("Pal starts no Pando: it uses one that is already running.")
                .radio(0, selected, Message::Folder),
        );
        let mut edit = settings::section().title("Folder list");
        for (i, f) in self.form.folders.iter().enumerate() {
            choose = choose.add(
                settings::item::builder(f.name.as_str())
                    .description(f.path.display().to_string())
                    .radio(i + 1, selected, Message::Folder),
            );
            edit = edit.add(settings::item(
                f.name.as_str(),
                widget::button::destructive("Remove").on_press(Message::RemoveFolder(i)),
            ));
        }
        edit = edit.add(settings::item_row(vec![
            widget::text_input("name (optional)", &self.folder_name)
                .on_input(Message::FolderName)
                .width(Length::Fixed(150.0))
                .into(),
            widget::text_input("folder, e.g. ~/projects/work", &self.folder_path)
                .on_input(Message::FolderPath)
                .on_submit(|_| Message::AddFolder)
                .width(Length::Fill)
                .into(),
            widget::button::standard("Browse…")
                .on_press(Message::BrowseFolder)
                .into(),
            widget::button::standard("Add")
                .on_press(Message::AddFolder)
                .into(),
        ]));
        widget::column::with_children(vec![
            choose.into(),
            widget::text::caption(
                "Pal runs `pando serve` in the chosen folder, so Pando uses that folder's \
                 configuration. Choosing another one stops it and starts a new one there; each \
                 folder keeps its own conversation. Pando creates `.pando` and `docs` in it.",
            )
            .into(),
            edit.into(),
        ])
        .spacing(12)
        .into()
    }

    /// Radio list of the fast voice models, or of any Pando model matching the search.
    fn model_picker(&self) -> Element<'_, Message> {
        let mut section = settings::section()
            .title("Fast model for voice")
            .add(settings::item(
                "Search all Pando models",
                widget::text_input("name, id or provider", &self.model_search)
                    .on_input(Message::ModelSearch)
                    .width(Length::Fixed(320.0)),
            ))
            .add(settings::item(
                "Pando's model list",
                widget::button::standard("Refresh").on_press(Message::RefreshModels),
            ));
        match &self.pando_models {
            None => {
                section = section.add(widget::text::caption("Asking Pando for its models…"));
            }
            Some(Err(e)) => {
                section = section.add(widget::text::caption(format!(
                    "Models unavailable ({e}). Start `pal daemon` with Pando running, or type an \
                     id above."
                )));
            }
            Some(Ok(list)) => {
                let visible = model::visible_models(list, &self.model_search, &self.form.model);
                if visible.is_empty() {
                    section = section.add(widget::text::caption("No matching models."));
                }
                let current = self.form.model.trim();
                let selected = visible.iter().position(|m| m.id == current);
                for (i, m) in visible.into_iter().enumerate() {
                    let id = m.id.clone();
                    section = section.add(
                        settings::item::builder(model::model_label(m))
                            .description(m.provider.clone())
                            .radio(i, selected, move |_| Message::PickModel(id.clone())),
                    );
                }
            }
        }
        section.into()
    }

    fn page_context(&self) -> Element<'_, Message> {
        let general = settings::section().title("What Pando sees").add(
            settings::item::builder("Send the focused window title")
                .description("The app id is always sent, except for excluded apps.")
                .toggler(self.form.send_title, Message::SendTitle),
        );
        let mut excluded = settings::section().title("Excluded apps (no context at all)");
        if self.form.exclude_apps.is_empty() {
            excluded = excluded.add(settings::item("None", widget::Space::new()));
        }
        for (i, app) in self.form.exclude_apps.iter().enumerate() {
            excluded = excluded.add(settings::item(
                app.as_str(),
                widget::button::destructive("Remove").on_press(Message::RemoveApp(i)),
            ));
        }
        excluded = excluded.add(settings::item_row(vec![
            widget::text_input("app id, e.g. org.keepassxc.KeePassXC", &self.new_app)
                .on_input(Message::NewApp)
                .on_submit(|_| Message::AddApp)
                .width(Length::Fill)
                .into(),
            widget::button::standard("Add")
                .on_press(Message::AddApp)
                .into(),
        ]));
        widget::column::with_children(vec![
            general.into(),
            excluded.into(),
            widget::text::caption("Context settings apply live when you save.").into(),
        ])
        .spacing(12)
        .into()
    }

    fn page_agent(&self) -> Element<'_, Message> {
        let mode = settings::section()
            .title("Agent mode")
            .add(
                settings::item::builder("Allow agent turns")
                    .description(
                        "Pando's tools (shell, web, sub-agents, desktop control) run without \
                         asking for each call. Chat turns refuse every permission request.",
                    )
                    .toggler(self.form.agent_enabled, Message::AgentEnabled),
            )
            .add(
                settings::item::builder("A click on the character starts an agent turn")
                    .description(
                        "Also the tray's Talk and `pal talk`. Wake-phrase turns stay chat turns \
                         until the speaker check exists. Text: `pal ask --agent`.",
                    )
                    .toggler(self.form.agent_click, Message::AgentClick),
            );
        let confirm = settings::section()
            .title("Confirmation")
            .add(
                settings::item::builder("Confirm phrase")
                    .description(
                        "What you say to allow an action Pando never approves on its own \
                     (dangerous commands, launching sub-agents). Anything else denies it.",
                    )
                    .control(
                        widget::text_input("confirmo", &self.form.confirm_phrase)
                            .on_input(Message::ConfirmPhrase)
                            .width(Length::Fixed(220.0)),
                    ),
            )
            .add(
                settings::item::builder("Add a random word")
                    .description(
                        "Pal asks for \"confirmo naranja\", with a different word each time, so a \
                     recording or a video of you cannot confirm.",
                    )
                    .toggler(self.form.challenge, Message::Challenge),
            );
        let state = match &self.status {
            Ok(st) if !st.agent.is_empty() => format!("Daemon: agent {}", st.agent),
            Ok(_) => "Daemon: agent mode not reported (older daemon)".to_owned(),
            Err(e) => format!("Daemon: {e}"),
        };
        widget::column::with_children(vec![
            mode.into(),
            confirm.into(),
            widget::text::body(state).into(),
            widget::text::caption(
                "Every agent turn, tool call and approval is logged to \
                 ~/.local/state/pando-pal/actions.log. Until Pando can keep its \
                 dangerous-command check under auto-approve, try agent mode in a test folder \
                 (Pando page). Applies live when you save.",
            )
            .into(),
        ])
        .spacing(12)
        .into()
    }

    fn page_presentation(&self) -> Element<'_, Message> {
        let (on, state) = match &self.status {
            Ok(st) => (
                st.presentation.starts_with("on"),
                if st.presentation.is_empty() {
                    "not reported (older daemon)".to_owned()
                } else {
                    st.presentation.clone()
                },
            ),
            Err(e) => (false, e.clone()),
        };
        let now = settings::section().title("Presentation mode").add(
            settings::item::builder("On")
                .description(format!(
                    "Say \"siguiente\", \"anterior\", \"página siguiente\", \"empieza la \
                     presentación\", \"sal de la presentación\" or \"pantalla en negro\" on \
                     its own: Pal sends the key to the focused window. Answers are not spoken. \
                     Now: {state}."
                ))
                .toggler(on, Message::PresentationNow),
        );
        let mut apps = settings::section().title("Apps that receive keys");
        if self.form.presentation_apps.is_empty() {
            apps = apps.add(settings::item(
                "None: no key is ever sent",
                widget::Space::new(),
            ));
        }
        for (i, app) in self.form.presentation_apps.iter().enumerate() {
            apps = apps.add(settings::item(
                app.as_str(),
                widget::button::destructive("Remove").on_press(Message::RemovePresentationApp(i)),
            ));
        }
        apps = apps.add(settings::item_row(vec![
            widget::text_input(
                "part of an app id, e.g. libreoffice",
                &self.new_presentation_app,
            )
            .on_input(Message::NewPresentationApp)
            .on_submit(|_| Message::AddPresentationApp)
            .width(Length::Fill)
            .into(),
            widget::button::standard("Add")
                .on_press(Message::AddPresentationApp)
                .into(),
        ]));
        widget::column::with_children(vec![
            now.into(),
            apps.into(),
            widget::text::caption(
                "The switch applies at once. The app list applies live when you save; a key \
                 goes to the focused window only when its app id contains one of these.",
            )
            .into(),
        ])
        .spacing(12)
        .into()
    }

    fn on_speaker_answer(
        &mut self,
        op: &'static str,
        r: Result<SpeakerReport, String>,
    ) -> Task<Message> {
        if op == "sample" || op == "test" || op == "download" {
            self.speaker_busy = false;
        }
        match r {
            Err(e) => {
                tracing::info!(op, "speaker: {e}");
                self.speaker_note = if op == "sample" {
                    format!("{e}. Try this sentence again.")
                } else {
                    e
                };
                if op == "status" {
                    self.speaker = Some(Err(self.speaker_note.clone()));
                }
                Task::none()
            }
            Ok(rep) => {
                if !rep.message.is_empty() {
                    self.speaker_note = match rep.score {
                        Some(s) if op == "test" => {
                            format!("{} Score {s} % (minimum {} %).", rep.message, rep.min_score)
                        }
                        _ => rep.message.clone(),
                    };
                }
                self.speaker = Some(Ok(rep));
                match (op, self.enrol_step) {
                    ("sample", Some(step)) => {
                        let next = step + 1;
                        if next >= SPEAKER_PHRASES.len() {
                            self.enrol_step = None;
                            return speaker_op("save");
                        }
                        self.enrol_step = Some(next);
                        Task::none()
                    }
                    ("save" | "forget", _) => Self::refresh_status(),
                    // The model loads in about a second after the download.
                    ("download", _) => cosmic::task::future(async {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        Message::SpeakerOp("status")
                    }),
                    _ => Task::none(),
                }
            }
        }
    }

    fn page_speaker(&self) -> Element<'_, Message> {
        let report = self.speaker.as_ref().and_then(|r| r.as_ref().ok());
        let has_profile = report.is_some_and(|r| r.profile.is_some());
        let profile_text = match &self.speaker {
            None => "Loading…".to_owned(),
            Some(Err(e)) => e.clone(),
            Some(Ok(r)) => match r.profile {
                Some(n) => format!("Recorded {} ({n} sentences)", r.created),
                None => "No voice profile yet".to_owned(),
            },
        };
        let model_text = match report {
            Some(r) if r.ready => "Loaded in pando-stt".to_owned(),
            Some(r) => format!("Unavailable: {}", r.why),
            None => "Unknown".to_owned(),
        };
        let mut profile = settings::section()
            .title("Your voice")
            .add(settings::item("Profile", widget::text::body(profile_text)))
            .add(settings::item(
                "Speaker model",
                widget::text::caption(model_text),
            ));
        let ready = report.is_some_and(|r| r.ready);
        let busy = self.speaker_busy;
        let on = |enabled: bool, m: Message| enabled.then_some(m);
        if report.is_some_and(|r| !r.ready && r.why.contains("not found")) {
            profile = profile.add(
                settings::item::builder("The speaker model is not installed")
                    .description(
                        "CAM++ (3D-Speaker, Apache-2.0), 28 MB from GitHub, checked against its \
                         SHA-256. It stays in ~/.local/share/pando-pal/speaker/.",
                    )
                    .control(
                        widget::button::suggested(if busy { "Downloading…" } else { "Download" })
                            .on_press_maybe(on(!busy, Message::SpeakerOp("download"))),
                    ),
            );
        }
        profile = profile.add(settings::item_row(vec![
            widget::button::suggested(if has_profile {
                "Record again"
            } else {
                "Record profile"
            })
            .on_press_maybe(on(
                ready && !busy && self.enrol_step.is_none(),
                Message::EnrolStart,
            ))
            .into(),
            widget::button::standard("Test my voice")
                .on_press_maybe(on(
                    ready && has_profile && !busy && self.enrol_step.is_none(),
                    Message::SpeakerOp("test"),
                ))
                .into(),
            widget::button::destructive("Delete profile")
                .on_press_maybe(on(
                    has_profile && !busy && self.enrol_step.is_none(),
                    Message::SpeakerOp("forget"),
                ))
                .into(),
        ]));
        let mut children: Vec<Element<'_, Message>> = vec![profile.into()];
        if let Some(step) = self.enrol_step {
            let phrase = SPEAKER_PHRASES.get(step).copied().unwrap_or_default();
            let enrol = settings::section()
                .title(format!(
                    "Recording: sentence {} of {}",
                    step + 1,
                    SPEAKER_PHRASES.len()
                ))
                .add(widget::text::title4(format!("«{phrase}»")))
                .add(settings::item_row(vec![
                    widget::button::suggested(if busy { "Listening…" } else { "Record" })
                        .on_press_maybe(on(!busy, Message::SpeakerOp("sample")))
                        .into(),
                    widget::button::standard("Cancel")
                        .on_press(Message::EnrolCancel)
                        .into(),
                ]));
            children.push(enrol.into());
            children.push(
                widget::text::caption(
                    "Press Record, then read the sentence in your normal voice at your usual \
                     distance from the microphone. Pal stops listening when you pause.",
                )
                .into(),
            );
        }
        if !self.speaker_note.is_empty() {
            children.push(widget::text::body(self.speaker_note.clone()).into());
        }
        let mut check = settings::section().title("Only obey my voice").add(
            settings::item::builder("Ignore other voices")
                .description(
                    "The wake phrase and the presentation commands count only in your voice. \
                     A click on the character always works.",
                )
                .toggler(self.form.speaker_check, Message::SpeakerCheck),
        );
        check = check.add(settings::item(
            format!("Minimum score {} %", self.form.speaker_min_score),
            widget::slider(
                f64::from(model::SPEAKER_MIN_SCORE_RANGE.0)
                    ..=f64::from(model::SPEAKER_MIN_SCORE_RANGE.1),
                f64::from(self.form.speaker_min_score),
                Message::SpeakerMinScore,
            )
            .step(1.0)
            .width(Length::Fixed(220.0)),
        ));
        children.push(check.into());
        if self.form.speaker_check && !has_profile {
            children.push(
                widget::text::body(
                    "Without a profile Pal ignores every wake phrase and command. Record one first.",
                )
                .into(),
            );
        }
        children.push(
            widget::text::caption(
                "The profile stays on this computer (~/.local/share/pando-pal/speaker.json). \
                 It tells your voice from other people's; it does not stop a recording or a \
                 clone of your voice, which is why sensitive actions also need the confirm \
                 phrase with a random word. Higher score: fewer strangers, more misses of your \
                 own voice. Use \"Test my voice\" to tune it. The switch and the score apply \
                 live when you save.",
            )
            .into(),
        );
        widget::column::with_children(children).spacing(12).into()
    }

    fn page_memory(&self) -> Element<'_, Message> {
        let learning = settings::section().title("Learning").add(
            settings::item::builder("Learn from what I say")
                .description(
                    "Keeps the rolling utterance log. Off pauses learning (the log is kept). \
                     Applies live when you save.",
                )
                .toggler(self.form.log_utterances, Message::LogUtterances),
        );
        let mut children: Vec<Element<'_, Message>> = vec![learning.into()];
        match &self.memory {
            None => children.push(widget::text::body("Loading…").into()),
            Some(Err(e)) => {
                children.push(widget::text::body(format!("Memory unavailable: {e}")).into())
            }
            Some(Ok(view)) => {
                if view.is_empty() {
                    children.push(
                        widget::text::body(
                            "Nothing learned yet. Say \"recuerda que …\" to teach Pal a fact.",
                        )
                        .into(),
                    );
                }
                children.push(fact_section("Facts", &view.facts));
                children.push(fact_section("Aliases", &view.aliases));
                let mut sc = settings::section().title("Shortcuts (read-only)");
                if view.shortcuts.is_empty() {
                    sc = sc.add(settings::item("None", widget::Space::new()));
                }
                for s in &view.shortcuts {
                    let off = if s.enabled { "" } else { " (disabled)" };
                    sc = sc.add(settings::item(
                        format!("\"{}\"{off}", s.phrase),
                        widget::text::caption(format!("{} · used {}×", s.action, s.uses)),
                    ));
                }
                children.push(sc.into());
            }
        }
        let export = settings::section()
            .title("Export")
            .add(settings::item_row(vec![
                widget::text_input(DEFAULT_EXPORT, &self.export_path)
                    .on_input(Message::ExportPath)
                    .width(Length::Fill)
                    .into(),
                widget::button::standard("Export JSON")
                    .on_press(Message::Export)
                    .into(),
                widget::button::text("Reload")
                    .on_press(Message::RefreshMemory)
                    .into(),
            ]));
        children.push(export.into());
        widget::column::with_children(children).spacing(12).into()
    }

    fn page_hotkey(&self) -> Element<'_, Message> {
        let steps = settings::section()
            .title("Talk shortcut")
            .add(settings::item(
                "1. Open COSMIC Settings › Keyboard › Keyboard shortcuts › Custom shortcuts",
                widget::Space::new(),
            ))
            .add(settings::item(
                "2. Add a shortcut whose command is",
                widget::row::with_children(vec![
                    widget::text::monotext(TALK_COMMAND).into(),
                    widget::button::standard("Copy command")
                        .on_press(Message::CopyCommand)
                        .into(),
                ])
                .spacing(8)
                .align_y(Alignment::Center),
            ))
            .add(settings::item(
                "3. Press it to start talking; press again to stop",
                widget::Space::new(),
            ));
        widget::column::with_children(vec![
            steps.into(),
            widget::text::caption(
                "Pal never grabs keys itself: COSMIC runs `pal talk`, which talks to the daemon.",
            )
            .into(),
        ])
        .spacing(12)
        .into()
    }

    fn page_about(&self) -> Element<'_, Message> {
        let daemon = match &self.status {
            Ok(s) => format!(
                "running (pid {}, v{}, up {} s)",
                s.pid, s.version, s.uptime_secs
            ),
            Err(e) => e.clone(),
        };
        let mut sec = settings::section()
            .title("Pando Pal")
            .add(settings::item(
                "Version",
                widget::text::body(env!("CARGO_PKG_VERSION")),
            ))
            .add(settings::item("Licence", widget::text::body("MIT")))
            .add(settings::item(
                "Config file",
                widget::text::caption(self.config_path.display().to_string()),
            ))
            .add(settings::item("Daemon", widget::text::caption(daemon)));
        if let Ok(s) = &self.status {
            for (k, v) in [
                ("Voice", &s.voice),
                ("Memory", &s.memory),
                ("Overlay", &s.overlay),
                ("Tray", &s.tray),
            ] {
                sec = sec.add(settings::item(k, widget::text::caption(v.clone())));
            }
        }
        sec.into()
    }
}

fn restart_hint(text: &'static str) -> Element<'static, Message> {
    widget::text::caption(text).into()
}

fn fact_section<'a>(title: &'a str, rows: &'a [model::FactRow]) -> Element<'a, Message> {
    let mut sec = settings::section().title(title);
    if rows.is_empty() {
        sec = sec.add(settings::item("None", widget::Space::new()));
    }
    for f in rows {
        sec = sec.add(settings::item(
            f.label(),
            widget::button::destructive("Delete").on_press(Message::Forget(f.id)),
        ));
    }
    sec.into()
}

/// The desktop's folder chooser (XDG portal).
async fn browse_folder() -> Result<Option<PathBuf>, String> {
    use cosmic::dialog::file_chooser::{Error, open::Dialog};
    match Dialog::new().title("Pando folder").open_folder().await {
        Ok(r) => r
            .url()
            .to_file_path()
            .map(Some)
            .map_err(|()| format!("{} is not a local folder", r.url())),
        Err(Error::Cancelled) => Ok(None),
        Err(e) => Err(format!("{e}; type the path instead")),
    }
}

/// Pando's chat models over IPC.
fn pando_models() -> Result<Vec<ModelChoice>, String> {
    let r = ipc(Command::PandoModels)?;
    pal_ipc::parse_models(r.text.as_deref().unwrap_or("[]")).map_err(|e| e.to_string())
}

/// `memory <op>` over IPC, returning the text output.
fn memory_op(op: &str, key: Option<String>) -> Result<String, String> {
    ipc(Command::Memory {
        op: op.to_owned(),
        key,
    })
    .map(|r| r.text.unwrap_or_default())
}

impl cosmic::Application for App {
    type Executor = executor::Default;
    type Flags = Flags;
    type Message = Message;

    const APP_ID: &'static str = "io.github.pando.PalSettings";

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, flags: Flags) -> (Self, Task<Message>) {
        let mut nav = nav_bar::Model::default();
        for p in Page::ALL {
            nav.insert()
                .text(p.title())
                .icon(widget::icon::from_name(p.icon()))
                .data(p);
        }
        nav.activate_position(0);
        let form = Form::from_config(&flags.config);
        let mut app = App {
            core,
            nav,
            config_path: flags.config_path,
            preview: preview_handle(form.colour, form.shape),
            saved: flags.config,
            form,
            models_dir: PathBuf::new(),
            voices: Vec::new(),
            speakers: Vec::new(),
            stt: WorkerInfo::Missing(String::new()),
            tts: WorkerInfo::Missing(String::new()),
            status: Err("checking the daemon…".to_owned()),
            memory: None,
            pando_models: None,
            model_search: String::new(),
            folder_name: String::new(),
            folder_path: String::new(),
            new_app: String::new(),
            new_presentation_app: String::new(),
            speaker: None,
            enrol_step: None,
            speaker_busy: false,
            speaker_note: String::new(),
            export_path: DEFAULT_EXPORT.to_owned(),
            notice: flags
                .load_error
                .map(|e| format!("Config not loaded ({e}); showing defaults.")),
        };
        app.refresh_voices();
        app.set_header_title("Pando Pal".to_owned());
        let title = match app.core.main_window_id() {
            Some(id) => app.set_window_title("Pando Pal Settings".to_owned(), id),
            None => Task::none(),
        };
        (
            app,
            Task::batch([
                title,
                Self::refresh_status(),
                Self::refresh_memory(),
                Self::refresh_models(),
            ]),
        )
    }

    fn nav_model(&self) -> Option<&nav_bar::Model> {
        Some(&self.nav)
    }

    fn on_nav_select(&mut self, id: nav_bar::Id) -> Task<Message> {
        self.nav.activate(id);
        match self.nav.active_data::<Page>() {
            Some(Page::Memory) => return Self::refresh_memory(),
            Some(Page::Speaker) => return speaker_op("status"),
            Some(Page::Pando) if !matches!(self.pando_models, Some(Ok(_))) => {
                return Self::refresh_models();
            }
            _ => {}
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Message> {
        cosmic::iced::time::every(STATUS_EVERY).map(|_| Message::RefreshStatus)
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Colour(c) => {
                self.form.colour = c;
                self.preview = preview_handle(c, self.form.shape);
            }
            Message::Size(percent) => self.form.set_size(percent),
            Message::Shape(s) => {
                self.form.shape = s;
                self.preview = preview_handle(self.form.colour, s);
            }
            Message::Voice(i) => {
                if let Some(v) = self.voices.get(i) {
                    self.form.voice.clone_from(v);
                    let own = model::own_voices_dir();
                    self.speakers = model::voice_speakers(v, &self.models_dir, own.as_deref());
                    if !self.speakers.is_empty() && !self.speakers.contains(&self.form.speaker) {
                        self.form.speaker = self.speakers.first().cloned().unwrap_or_default();
                    }
                }
            }
            Message::Speaker(i) => {
                if let Some(s) = self.speakers.get(i) {
                    self.form.speaker.clone_from(s);
                }
            }
            Message::Language(i) => {
                if let Some((code, _)) = LANGUAGES.get(i) {
                    self.form.language = (*code).to_owned();
                }
            }
            Message::EndOfSpeech(ms) => self.form.set_end_of_speech(ms),
            Message::AssistantName(s) => self.form.assistant_name = s,
            Message::WakeEnabled(on) => self.form.wake_enabled = on,
            Message::WakePhrases(s) => self.form.wake_phrases = s,
            Message::FollowUp(secs) => self.form.follow_up_secs = secs.round() as u64,
            Message::Folder(i) => {
                self.form.folder = i
                    .checked_sub(1)
                    .and_then(|i| self.form.folders.get(i))
                    .map(|f| f.path.clone());
            }
            Message::FolderName(s) => self.folder_name = s,
            Message::FolderPath(s) => self.folder_path = s,
            Message::BrowseFolder => {
                return cosmic::task::future(async { Message::Browsed(browse_folder().await) });
            }
            Message::Browsed(r) => match r {
                Ok(Some(path)) => {
                    self.folder_path = path.display().to_string();
                    self.add_folder();
                }
                Ok(None) => {}
                Err(e) => self.notice = Some(format!("Folder chooser failed: {e}")),
            },
            Message::AddFolder => self.add_folder(),
            Message::RemoveFolder(i) => self.form.remove_folder(i),
            Message::Endpoint(s) => self.form.endpoint = s,
            Message::Model(s) => self.form.model = s,
            Message::RefreshModels => {
                self.pando_models = None;
                return Self::refresh_models();
            }
            Message::PandoModels(r) => {
                match &r {
                    Ok(m) => tracing::info!(models = m.len(), "pando models loaded"),
                    Err(e) => tracing::info!("pando models unavailable: {e}"),
                }
                self.pando_models = Some(r);
            }
            Message::PickModel(id) => self.form.model = id,
            Message::ModelSearch(s) => self.model_search = s,
            Message::SendTitle(b) => self.form.send_title = b,
            Message::NewApp(s) => self.new_app = s,
            Message::AddApp => {
                if self.form.add_excluded(&self.new_app) {
                    self.new_app.clear();
                }
            }
            Message::RemoveApp(i) => self.form.remove_excluded(i),
            Message::LogUtterances(b) => self.form.log_utterances = b,
            Message::AgentEnabled(b) => self.form.agent_enabled = b,
            Message::AgentClick(b) => self.form.agent_click = b,
            Message::ConfirmPhrase(s) => self.form.confirm_phrase = s,
            Message::Challenge(b) => self.form.challenge = b,
            Message::PresentationNow(on) => {
                return blocking(
                    move || ipc(Command::Presentation { on: Some(on) }),
                    |r| {
                        Message::Status(r.and_then(|resp| {
                            resp.state
                                .map(Box::new)
                                .ok_or_else(|| "no state in reply".to_owned())
                        }))
                    },
                );
            }
            Message::NewPresentationApp(s) => self.new_presentation_app = s,
            Message::AddPresentationApp => {
                if self.form.add_presentation_app(&self.new_presentation_app) {
                    self.new_presentation_app.clear();
                }
            }
            Message::RemovePresentationApp(i) => self.form.remove_presentation_app(i),
            Message::SpeakerCheck(b) => self.form.speaker_check = b,
            Message::SpeakerMinScore(v) => self.form.speaker_min_score = v.round() as u8,
            Message::SpeakerOp(op) => {
                if op == "sample" || op == "test" {
                    self.speaker_busy = true;
                    self.speaker_note = "Listening…".into();
                }
                if op == "download" {
                    self.speaker_busy = true;
                    self.speaker_note = "Downloading the speaker model (28 MB)…".into();
                }
                return speaker_op(op);
            }
            Message::EnrolStart => {
                self.enrol_step = Some(0);
                self.speaker_note.clear();
                return speaker_op("discard");
            }
            Message::EnrolCancel => {
                self.enrol_step = None;
                self.speaker_busy = false;
                self.speaker_note = "Recording cancelled.".into();
                return speaker_op("discard");
            }
            Message::SpeakerAnswer(op, r) => return self.on_speaker_answer(op, r),
            Message::Save => return self.save(),
            Message::Revert => {
                self.form = Form::from_config(&self.saved);
                self.preview = preview_handle(self.form.colour, self.form.shape);
                self.notice = None;
            }
            Message::Saved(r) => {
                let text = r.unwrap_or_else(|e| e);
                tracing::info!("{text}");
                self.notice = Some(text);
                return Self::refresh_status();
            }
            Message::RefreshStatus => return Self::refresh_status(),
            Message::Status(s) => {
                match &s {
                    Ok(st) => tracing::debug!(pando = %st.pando, "daemon status"),
                    Err(e) => tracing::debug!("daemon status: {e}"),
                }
                self.status = s;
            }
            Message::RefreshMemory => return Self::refresh_memory(),
            Message::Memory(r) => {
                let view = r.and_then(|json| MemoryView::from_export(&json));
                match &view {
                    Ok(v) => tracing::info!(
                        facts = v.facts.len(),
                        aliases = v.aliases.len(),
                        shortcuts = v.shortcuts.len(),
                        "memory loaded"
                    ),
                    Err(e) => tracing::info!("memory unavailable: {e}"),
                }
                self.memory = Some(view);
            }
            Message::Forget(id) => {
                return blocking(
                    move || memory_op("forget", Some(model::forget_key(id))),
                    Message::Forgot,
                );
            }
            Message::Forgot(r) => {
                self.notice = Some(r.unwrap_or_else(|e| format!("Not deleted: {e}")));
                return Self::refresh_memory();
            }
            Message::ExportPath(s) => self.export_path = s,
            Message::Export => {
                let raw = if self.export_path.trim().is_empty() {
                    DEFAULT_EXPORT.to_owned()
                } else {
                    self.export_path.clone()
                };
                let path = model::expand_home(&raw);
                return blocking(
                    move || {
                        let json = memory_op("export", None)?;
                        std::fs::write(&path, json)
                            .map_err(|e| format!("{}: {e}", path.display()))?;
                        Ok(format!("Exported to {}", path.display()))
                    },
                    Message::Exported,
                );
            }
            Message::Exported(r) => {
                self.notice = Some(r.unwrap_or_else(|e| format!("Export failed: {e}")));
            }
            Message::CopyCommand => {
                self.notice = Some(format!("Copied `{TALK_COMMAND}` to the clipboard."));
                return cosmic::iced::clipboard::write::<cosmic::Action<Message>>(
                    TALK_COMMAND.to_owned(),
                );
            }
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let page = self
            .nav
            .active_data::<Page>()
            .copied()
            .unwrap_or(Page::About);
        let body = match page {
            Page::Appearance => self.page_appearance(),
            Page::Voice => self.page_voice(),
            Page::Pando => self.page_pando(),
            Page::Context => self.page_context(),
            Page::Agent => self.page_agent(),
            Page::Speaker => self.page_speaker(),
            Page::Presentation => self.page_presentation(),
            Page::Memory => self.page_memory(),
            Page::Hotkey => self.page_hotkey(),
            Page::About => self.page_about(),
        };
        let mut footer: Vec<Element<'_, Message>> = Vec::new();
        footer.push(
            widget::text::caption(self.notice.clone().unwrap_or_default())
                .width(Length::Fill)
                .into(),
        );
        let dirty = self.dirty();
        footer.push(
            widget::button::standard("Revert")
                .on_press_maybe(dirty.then_some(Message::Revert))
                .into(),
        );
        footer.push(
            widget::button::suggested("Save")
                .on_press_maybe(dirty.then_some(Message::Save))
                .into(),
        );
        let content = widget::column::with_children(vec![
            widget::text::title3(page.title()).into(),
            widget::scrollable::vertical(widget::container(body).padding([0, 16, 0, 0]))
                .height(Length::Fill)
                .into(),
            widget::row::with_children(footer)
                .spacing(8)
                .align_y(Alignment::Center)
                .into(),
        ])
        .spacing(12)
        .padding(16);
        widget::container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
