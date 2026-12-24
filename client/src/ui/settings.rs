//! Settings, in sections down a rail as OpenController lays them out: your profile, voice and
//! sound, camera and background, appearance and language, sounds, advanced. Changes apply as they
//! are made, with no Save button.

mod privacy;
pub(crate) mod profile;

use crate::core::settings::{Background, CustomTheme, HardwareEncoding, HotkeyAction, Language, NoiseSuppressor, OverlayCorner};
use crate::hotkeys::Combo;
use crate::media::audio::{self, DeviceInfo, MicGuard};
use crate::media::camera;
use crate::media::diagnose;
use crate::media::video::FrameSlot;
use crate::media::voice::{Voice, apply_mic_levels, apply_mic_prefs, cue_volume, gate_threshold};
use crate::prefs::{prefs, set_prefs};
use crate::session::Session;
use crate::text_field::{TextField, TextFieldEvent};
use crate::theme::{self, Choice, CustomColors, Scene, Theme, current, hex, px, radius, text, to_hex};
use crate::ui::camera::Preview;
use crate::ui::hotkeys;
use crate::ui::overlay::{self, Dismiss, dialog_card, select};
use crate::ui::server::ServerView;
use crate::widgets::*;
use gpui::AnimationExt;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement,
    Pixels, Render, SharedString, Size, StatefulInteractiveElement, Styled, Task, WeakEntity, Window, WindowAppearance, div,
};
use std::time::Duration;

/// What the settings file holds, as against this view.
type Stored = crate::core::settings::Settings;

/// The dialog's width, and what is left of it for a section beside the rail and its margins.
const DIALOG_W: f32 = 880.;
const SECTION_W: f32 = DIALOG_W - 210. - 48. - 2. - 8.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Profile,
    Voice,
    Camera,
    Appearance,
    Sounds,
    Hotkeys,
    InGame,
    Privacy,
    Advanced,
}

impl Section {
    /// In the rail's order.
    const ALL: [Section; 9] = [
        Section::Profile,
        Section::Voice,
        Section::Camera,
        Section::Appearance,
        Section::Sounds,
        Section::Hotkeys,
        Section::InGame,
        Section::Privacy,
        Section::Advanced,
    ];

    fn id(self) -> &'static str {
        match self {
            Section::Profile => "nav-profile",
            Section::Voice => "nav-voice",
            Section::Camera => "nav-camera",
            Section::Appearance => "nav-appearance",
            Section::Sounds => "nav-sounds",
            Section::Hotkeys => "nav-hotkeys",
            Section::InGame => "nav-in-game",
            Section::Privacy => "nav-privacy",
            Section::Advanced => "nav-advanced",
        }
    }

    /// Its icon in the rail; none for your profile, which wears your picture.
    fn glyph(self) -> Option<&'static str> {
        match self {
            Section::Profile => None,
            Section::Voice => Some("mic"),
            Section::Camera => Some("camera"),
            Section::Appearance => Some("palette"),
            Section::Sounds => Some("music"),
            Section::Hotkeys => Some("keyboard"),
            Section::InGame => Some("layers"),
            Section::Privacy => Some("lock"),
            Section::Advanced => Some("settings"),
        }
    }

    /// Its name in the rail.
    fn nav_label(self) -> &'static str {
        match self {
            Section::Profile => tr!("Profile", "Perfil"),
            Section::Voice => tr!("Voice and sound", "Voz e som"),
            Section::Camera => tr!("Camera", "Câmera"),
            Section::Appearance => tr!("Appearance", "Aparência"),
            Section::Sounds => tr!("Sounds", "Sons"),
            Section::Hotkeys => tr!("Hotkeys", "Atalhos globais"),
            Section::InGame => tr!("In game", "Durante o jogo"),
            Section::Privacy => tr!("Privacy", "Privacidade"),
            Section::Advanced => tr!("Advanced", "Avançado"),
        }
    }

    /// Its title over it.
    fn heading(self) -> &'static str {
        match self {
            Section::Profile => tr!("Your profile", "Seu perfil"),
            Section::Voice => tr!("Voice and sound", "Voz e som"),
            Section::Camera => tr!("Camera and background", "Câmera e fundo"),
            Section::Appearance => tr!("Appearance and language", "Aparência e idioma"),
            Section::Sounds => tr!("Sounds", "Sons"),
            Section::Hotkeys => tr!("Hotkeys", "Atalhos globais"),
            Section::InGame => tr!("Overlay, replays and drawing", "Sobreposição, clipes e rabiscos"),
            Section::Privacy => tr!("Private messages", "Mensagens privadas"),
            Section::Advanced => tr!("Advanced", "Avançado"),
        }
    }
}

/// What a device list calls the system's own choice.
pub(crate) fn system_default_label() -> &'static str {
    if cfg!(windows) { tr!("Windows default", "Padrão do Windows") } else { tr!("System default", "Padrão do sistema") }
}

/// Where the meter's bar ends for a microphone level: the old client's scale, sqrt(rms / 0.25).
fn meter_position(rms: f32) -> f32 {
    (rms / 0.25).sqrt().clamp(0., 1.)
}

/// The palettes' swatches and the colour themes' page shades, which depend only on the window's
/// light or dark and the custom colours: worked out once for those, not on every draw.
#[derive(Clone, Copy)]
struct Swatches {
    custom: Option<CustomColors>,
    /// Background, surface and accent, in `theme::palettes`' order.
    palettes: [[gpui::Hsla; 3]; 10],
    /// In `Scene::ALL`'s order.
    pages: [gpui::Hsla; 7],
}

/// A setting a switch turns on and off: how to read it, and how to set it.
#[derive(Clone, Copy)]
struct Flag {
    get: fn(&Stored) -> bool,
    set: fn(&mut Stored, bool),
}

/// The setting that is the field of this name: `flag!(echo_cancellation)`.
macro_rules! flag {
    ($field:ident) => {
        Flag { get: |p| p.$field, set: |p, on| p.$field = on }
    };
}

pub struct Settings {
    focus: FocusHandle,
    section: Section,
    inputs: Vec<DeviceInfo>,
    outputs: Vec<DeviceInfo>,
    cameras: Vec<camera::Device>,
    level: f32,
    gate_open: bool,
    _mic: Option<MicGuard>,
    /// The camera while the Camera section shows.
    preview: Preview,
    voice: Option<Entity<Voice>>,
    session: Entity<Session>,
    server: WeakEntity<ServerView>,
    profile: profile::Profile,
    custom: [Entity<TextField>; 4],
    /// The custom colour whose picker is open, and where the picker stands on it.
    picking: Option<(usize, [f32; 3])>,
    /// Each colour theme's picture drawn small for its swatch: None while it is drawn.
    scene_previews: std::collections::HashMap<Scene, Option<std::sync::Arc<gpui::RenderImage>>>,
    swatches: Option<Swatches>,
    appearance: WindowAppearance,
    test_steps: Vec<diagnose::Step>,
    test_outcome: Option<diagnose::Outcome>,
    testing: bool,
    /// The microphone's level as the meter last drew it, in hundredths of the bar, and the gate.
    drawn_level: (u8, bool),
    /// Reads the microphone while Voice shows.
    _meter: Option<Task<()>>,
    _subs: Vec<gpui::Subscription>,
}

impl EventEmitter<Dismiss> for Settings {}

impl Focusable for Settings {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Opens on your profile. `server` is the view it was opened from, which does the account's work.
pub fn open(voice: Option<Entity<Voice>>, session: Entity<Session>, server: WeakEntity<ServerView>, window: &mut Window, cx: &mut App) {
    let appearance = window.appearance();
    let view = cx.new(|cx| Settings::new(voice, session, server, appearance, cx));
    overlay::open_fixed_dialog(view, Settings::size, window, cx);
}

impl Settings {
    fn new(
        voice: Option<Entity<Voice>>,
        session: Entity<Session>,
        server: WeakEntity<ServerView>,
        appearance: WindowAppearance,
        cx: &mut Context<Self>,
    ) -> Settings {
        let c = prefs(cx).custom_theme.clone().unwrap_or(CustomTheme {
            bg: "#0f1116".into(),
            surface: "#171a21".into(),
            text: "#e6e8ee".into(),
            accent: "#5b8cff".into(),
        });
        let field = |i: usize, value: String, cx: &mut Context<Self>| {
            let f = cx.new(|cx| {
                let mut f = TextField::new(cx, false, 7);
                f.set_text(&value, cx);
                f
            });
            cx.subscribe(&f, move |this: &mut Settings, f, _: &TextFieldEvent, cx| {
                // A colour typed in moves its open picker there.
                if let Some((open, hsv)) = &mut this.picking
                    && *open == i
                    && let Some(c) = hex(&f.read(cx).text())
                {
                    *hsv = theme::to_hsv(c);
                }
                this.apply_custom(cx);
            })
            .detach();
            f
        };
        let custom = [field(0, c.bg, cx), field(1, c.surface, cx), field(2, c.text, cx), field(3, c.accent, cx)];
        // The dialog is drawn cached (`overlay::open_fixed_dialog`), so whatever it shows from
        // outside itself says when it changed: the settings, the session and the call, the
        // updater, the hotkeys' registration and the game being played.
        let mut subs = vec![
            cx.observe(&session, |_, _, cx| cx.notify()),
            cx.observe_global::<crate::prefs::Prefs>(|_, cx| cx.notify()),
            cx.observe_global::<crate::ui::hotkeys::Hotkeys>(|_, cx| cx.notify()),
            cx.observe_global::<crate::activity::Playing>(|_, cx| cx.notify()),
        ];
        if let Some(voice) = &voice {
            subs.push(cx.observe(voice, |_, _, cx| cx.notify()));
        }
        if let Some(updater) = crate::ui::updates::handle(cx) {
            subs.push(cx.observe(&updater, |_, _, cx| cx.notify()));
        }
        let profile = profile::Profile::new(&session, cx);
        let mut s = Settings {
            focus: cx.focus_handle(),
            section: Section::Voice,
            inputs: Vec::new(),
            outputs: Vec::new(),
            cameras: Vec::new(),
            level: 0.,
            gate_open: false,
            _mic: None,
            preview: Preview::default(),
            voice,
            session,
            server,
            profile,
            custom,
            picking: None,
            scene_previews: Default::default(),
            swatches: None,
            appearance,
            test_steps: Vec::new(),
            test_outcome: None,
            testing: false,
            drawn_level: (0, false),
            _meter: None,
            _subs: subs,
        };
        s.enter(Section::Profile, cx);
        s.load_devices(cx);
        s
    }

    fn load_devices(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (i, o, c) =
                cx.background_executor().spawn(async move { (audio::input_devices(), audio::output_devices(), camera::devices()) }).await;
            let _ = this.update(cx, |s, cx| {
                s.inputs = i;
                s.outputs = o;
                s.cameras = c;
                cx.notify();
            });
        })
        .detach();
    }

    /// The dialog's size: as wide as it is, and a fixed height (the rail stays put while sections
    /// of different lengths come and go) that a short window shrinks.
    fn size(window: &Window) -> Size<Pixels> {
        gpui::size(px(DIALOG_W), (window.viewport_size().height * 0.88).min(px(700.)))
    }

    fn enter(&mut self, section: Section, cx: &mut Context<Self>) {
        self.section = section;
        // The microphone and its meter only while they show; the camera only while its preview
        // does.
        let voice = section == Section::Voice;
        self._mic = voice.then(|| audio::audio().acquire_mic());
        self._meter = voice.then(|| Self::meter(cx));
        if section == Section::Camera {
            self.start_preview(cx);
        } else {
            self.stop_preview(cx);
        }
        cx.notify();
    }

    /// Reads the microphone's level for the meter. It falls back gently, as the old client's did,
    /// and the section is drawn again only when the bar would move a step or the gate opens or
    /// shuts, not on every reading.
    fn meter(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(60)).await;
                let ok = this.update(cx, |s, cx| {
                    let a = audio::audio();
                    s.level = a.mic.level.take().max(s.level * 0.8);
                    s.gate_open = a.mic.open.load(std::sync::atomic::Ordering::Relaxed);
                    let drawn = ((meter_position(s.level) * 100.).round() as u8, s.gate_open);
                    if drawn != s.drawn_level {
                        s.drawn_level = drawn;
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        })
    }

    fn start_preview(&mut self, cx: &mut Context<Self>) {
        let (device, bg) = (prefs(cx).voice_camera_id.clone(), prefs(cx).camera_background.clone());
        let soften = prefs(cx).camera_soften;
        self.preview.start(self.voice.as_ref(), &device, bg, soften, cx);
    }

    fn stop_preview(&mut self, cx: &mut Context<Self>) {
        self.preview.stop(cx);
    }

    fn set_background(&mut self, bg: Background, cx: &mut Context<Self>) {
        self.preview.set_background(bg.clone());
        if let Some(v) = &self.voice {
            let b = bg.clone();
            v.update(cx, |v, _| v.set_camera_background(b));
        }
        set_prefs(cx, |p| p.camera_background = bg);
        cx.notify();
    }

    fn set_soften(&mut self, amount: u32, cx: &mut Context<Self>) {
        self.preview.set_soften(amount);
        if let Some(v) = &self.voice {
            v.update(cx, |v, _| v.set_camera_soften(amount));
        }
        set_prefs(cx, |p| p.camera_soften = amount);
        cx.notify();
    }

    fn set_camera(&mut self, id: String, cx: &mut Context<Self>) {
        set_prefs(cx, |p| p.voice_camera_id = id);
        self.stop_preview(cx);
        // A camera already in the call moves over first, for the preview to show its new tile.
        if let Some(v) = self.voice.clone()
            && v.read(cx).camera_on()
        {
            let (device, bg) = (prefs(cx).voice_camera_id.clone(), prefs(cx).camera_background.clone());
            let soften = prefs(cx).camera_soften;
            v.update(cx, |v, cx| {
                v.stop_camera(cx);
                v.start_camera(&device, bg, soften, cx);
            });
        }
        self.start_preview(cx);
    }

    fn run_test(&mut self, cx: &mut Context<Self>) {
        let api = self.session.read(cx).api.clone();
        if self.testing {
            return;
        }
        self.testing = true;
        self.test_steps.clear();
        self.test_outcome = None;
        let (tx, rx) = async_channel::unbounded::<diagnose::Step>();
        let task = crate::core::run(async move {
            diagnose::run(api, move |s| {
                let _ = tx.send_blocking(s);
            })
            .await
        });
        cx.spawn(async move |this, cx| {
            let steps = async {
                while let Ok(step) = rx.recv().await {
                    let _ = this.update(cx, |s, cx| {
                        match s.test_steps.iter_mut().find(|x| x.name == step.name) {
                            Some(x) => *x = step,
                            None => s.test_steps.push(step),
                        }
                        cx.notify();
                    });
                }
            };
            let (outcome, _) = futures::join!(task, steps);
            let _ = this.update(cx, |s, cx| {
                s.testing = false;
                s.test_outcome = Some(outcome);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply_custom(&mut self, cx: &mut Context<Self>) {
        let v: Vec<String> = self.custom.iter().map(|f| f.read(cx).text()).collect();
        if v.iter().all(|x| hex(x).is_some()) {
            let ct = CustomTheme { bg: v[0].clone(), surface: v[1].clone(), text: v[2].clone(), accent: v[3].clone() };
            set_prefs(cx, |p| {
                p.theme = Choice::Custom.key().into();
                p.custom_theme = Some(ct);
            });
        }
    }

    /// Opens the picker on one custom colour, or closes it if it was open there.
    fn toggle_picker(&mut self, i: usize, cx: &mut Context<Self>) {
        self.picking = match self.picking {
            Some((open, _)) if open == i => None,
            _ => Some((i, theme::to_hsv(hex(&self.custom[i].read(cx).text()).unwrap_or(0)))),
        };
        cx.notify();
    }

    fn pick_colour(&mut self, hsv: [f32; 3], cx: &mut Context<Self>) {
        let Some((i, _)) = self.picking else { return };
        self.picking = Some((i, hsv));
        let text = to_hex(theme::from_hsv(hsv));
        self.custom[i].update(cx, |f, cx| f.set_text(&text, cx));
        self.apply_custom(cx);
        cx.notify();
    }

    fn pick_palette(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if choice == Choice::Custom && prefs(cx).custom_theme.is_none() {
            // Custom starts from the palette in use.
            let t = current();
            let to = |c: gpui::Hsla| {
                let r = c.to_rgb();
                let b = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
                to_hex(b(r.r) << 16 | b(r.g) << 8 | b(r.b))
            };
            let vals = [to(t.base), to(t.pane), to(t.text), to(t.accent)];
            for (f, v) in self.custom.iter().zip(vals.iter()) {
                f.update(cx, |f, cx| f.set_text(v, cx));
            }
            self.apply_custom(cx);
        } else {
            set_prefs(cx, |p| p.theme = choice.key().into());
        }
        if choice != Choice::Custom {
            self.picking = None;
        } else if self.picking.is_none() {
            // Straight to the accent, the colour most often wanted changed.
            self.toggle_picker(3, cx);
        }
        cx.notify();
    }

    // Sections.

    fn voice_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let p = prefs(cx);
        let (gain, sensitivity, noise) = (p.mic_gain, p.mic_sensitivity, (p.noise_suppression, p.noise_suppressor));
        // A device that is gone shows, and is ticked, as the system's default the call falls back to.
        let known = |list: &[DeviceInfo], id: &str| if list.iter().any(|d| d.id == id) { id.to_string() } else { String::new() };
        let (input, output) = (known(&self.inputs, &p.voice_input_id), known(&self.outputs, &p.voice_output_id));
        let devices = |list: &[DeviceInfo]| {
            std::iter::once((String::new(), system_default_label().to_string()))
                .chain(list.iter().map(|d| (d.id.clone(), d.name.clone())))
                .collect::<Vec<_>>()
        };
        let (ins, outs) = (devices(&self.inputs), devices(&self.outputs));
        let gate = gate_threshold(sensitivity);
        let (level, gate_open) = (f32::from(self.drawn_level.0) / 100., self.drawn_level.1);
        let gate_range = Range { lowest: Some(tr!("Off", "Desligada")), ..Range::new(0., 100., 1., "") };
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(field(
                tr!("Microphone", "Microfone"),
                select("mic", &input, ins, system_default_label(), t, cx, |_, id, cx| {
                    set_prefs(cx, |p| p.voice_input_id = id);
                    apply_mic_prefs(cx);
                }),
                t,
            ))
            .child(field(
                tr!("Speakers or headphones", "Alto-falantes ou fones"),
                select("out", &output, outs, system_default_label(), t, cx, |_, id, cx| {
                    set_prefs(cx, |p| p.voice_output_id = id.clone());
                    audio::audio().set_output(&id);
                }),
                t,
            ))
            .child(level_slider("mic-gain", tr!("Input volume", "Volume de entrada"), gain as f32, Range::volume(200.), t, |v, cx| {
                set_prefs(cx, |p| p.mic_gain = v as u32);
                apply_mic_levels(cx);
            }))
            .child(
                level_slider(
                    "mic-gate",
                    tr!("Input sensitivity", "Sensibilidade de entrada"),
                    sensitivity as f32,
                    gate_range,
                    t,
                    |v, cx| {
                        set_prefs(cx, |p| p.mic_sensitivity = v as u32);
                        apply_mic_levels(cx);
                    },
                )
                // The live meter, with the gate's threshold on it.
                .child(progress_bar(level, 8., if gate_open { t.success } else { t.text3 }, t).when(gate > 0., |d| {
                    d.child(div().absolute().top_0().h_full().w(px(2.)).bg(t.caution).left(gpui::relative(meter_position(gate))))
                }))
                .child(caption(
                    if sensitivity == 0 {
                        tr!(
                            "Everything the microphone hears is sent. Raise it to cut out background noise between words.",
                            "Tudo o que o microfone capta é enviado. Aumente para cortar o ruído de fundo entre as palavras."
                        )
                    } else {
                        tr!("Below the amber line, nothing is sent.", "Abaixo da linha âmbar, nada é enviado.")
                    },
                    t.text3,
                )),
            )
            .child(toggle_row(
                "echo",
                tr!("Echo cancellation", "Cancelamento de eco"),
                tr!("Stops others hearing themselves through your speakers.", "Evita que os outros se ouçam pelos seus alto-falantes."),
                flag!(echo_cancellation),
                Some(|cx| apply_mic_prefs(cx)),
                t,
                cx,
            ))
            .child(toggle_row(
                "auto-gain",
                tr!("Automatic gain", "Ganho automático"),
                tr!(
                    "Evens out your voice, so a quiet microphone is heard as well as a loud one.",
                    "Iguala o volume da sua voz, para um microfone baixo ser ouvido tão bem quanto um alto."
                ),
                flag!(auto_gain),
                Some(|cx| apply_mic_prefs(cx)),
                t,
                cx,
            ))
            .child(noise_row(noise, t, cx))
            .child(toggle_row(
                "confirm-join",
                tr!("Ask before joining a voice channel", "Perguntar antes de entrar num canal de voz"),
                tr!(
                    "A click on a voice channel asks first, so a stray one doesn't put you on the air.",
                    "Um clique num canal de voz pergunta antes, para um clique sem querer não te colocar no ar."
                ),
                flag!(confirm_voice_join),
                None,
                t,
                cx,
            ))
            .child(toggle_row(
                "confirm-server-switch",
                tr!("Ask before leaving a call for another server", "Perguntar antes de sair de uma chamada para outro servidor"),
                tr!(
                    "Going to another server keeps you in your voice channel or call; answering or making a call there ends it, so that asks first.",
                    "Ir para outro servidor mantém você no canal de voz ou na chamada; atender ou fazer uma chamada lá encerra ela, então isso pergunta antes."
                ),
                flag!(confirm_server_switch),
                None,
                t,
                cx,
            ))
            .child(toggle_row(
                "join-muted",
                tr!("Join calls and voice channels muted", "Entrar mutado nas chamadas e canais de voz"),
                tr!(
                    "Your microphone starts off in every voice channel and call, switching rooms included; unmute when you want to talk.",
                    "Seu microfone começa desligado em todo canal de voz e chamada, inclusive ao trocar de sala; desmute quando quiser falar."
                ),
                flag!(join_muted),
                None,
                t,
                cx,
            ))
            .into_any_element()
    }

    fn camera_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let p = prefs(cx);
        // A saved camera that is gone falls back to the first, as the capture does.
        let picked = self.cameras.iter().find(|d| d.id == p.voice_camera_id).or(self.cameras.first()).map(|d| d.id.clone());
        let current_bg = p.camera_background.clone();
        let soften = p.camera_soften;
        let cams: Vec<(String, String)> = self.cameras.iter().map(|d| (d.id.clone(), d.name.clone())).collect();
        let grid = crate::ui::camera::backgrounds(&current_bg, false, t, cx, |s: &mut Settings, bg, cx| s.set_background(bg, cx));
        let blur = if let Background::Blur { strength } = current_bg { Some(strength) } else { None };
        let me = cx.entity().downgrade();
        let me2 = me.clone();
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            // As wide as the section, in the camera's own shape: the whole picture, no bars.
            .child(self.preview.fitted(SECTION_W, 380., t, cx))
            .child(field(
                tr!("Camera", "Câmera"),
                select(
                    "camera",
                    picked.as_deref().unwrap_or_default(),
                    cams,
                    tr!("No camera found", "Nenhuma câmera encontrada"),
                    t,
                    cx,
                    |s: &mut Settings, id, cx| s.set_camera(id, cx),
                ),
                t,
            ))
            .child(crate::ui::camera::soften_slider(soften, t, move |v, cx| {
                let _ = me2.update(cx, |s, cx| s.set_soften(v, cx));
            }))
            .child(caption(
                tr!(
                    "For a camera that comes out washed out, with too much light and contrast.",
                    "Para uma câmera que sai estourada, com luz e contraste demais."
                ),
                t.text3,
            ))
            .child(group(tr!("Background", "Fundo"), grid, t))
            .when_some(blur, |d, strength| {
                d.child(level_slider(
                    "blur",
                    tr!("Blur strength", "Intensidade do desfoque"),
                    strength as f32,
                    Range::new(2., 30., 1., ""),
                    t,
                    move |v, cx| {
                        let _ = me.update(cx, |s, cx| s.set_background(Background::Blur { strength: v as u32 }, cx));
                    },
                ))
            })
            .child(caption(
                tr!(
                    "Only you see the preview mirrored. Backgrounds are worked out on this computer; nothing leaves it but the finished picture.",
                    "Só você vê a prévia espelhada. Os fundos são feitos neste computador; nada sai dele além da imagem pronta."
                ),
                t.text3,
            ))
            .into_any_element()
    }

    /// The palettes' swatches and the colour themes' page shades for the custom colours in use.
    fn swatches(&mut self, custom: Option<CustomColors>) -> Swatches {
        match self.swatches {
            Some(s) if s.custom == custom => s,
            _ => {
                let s = Swatches {
                    custom,
                    palettes: theme::palettes().map(|(choice, _)| theme::swatches(choice, self.appearance, custom.as_ref())),
                    pages: Scene::ALL.map(|scene| Theme::new(Choice::Scene(scene), self.appearance, None).base),
                };
                self.swatches = Some(s);
                s
            }
        }
    }

    fn appearance_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let p = prefs(cx);
        let custom = p.custom_theme.as_ref().and_then(CustomColors::from_settings);
        let (picked, app_icon, scale) = (Choice::of(&p.theme), p.app_icon.clone(), p.ui_scale);
        let swatches = self.swatches(custom);
        let hover = t.stroke_strong;
        let ring = t.accent_text;
        // A choice in a grid: its picture, framed in the accent once picked, over its name.
        let tile = |id: gpui::ElementId, width: f32, on: bool, size: f32, name: &'static str, picture: gpui::Div, t: &Theme| {
            pressable(id, None, t)
                .w(px(width))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .rounded(px(radius::CONTROL))
                .focus_visible(move |s| s.bg(ring.opacity(0.16)))
                .child(picture)
                .child(div().w_full().text_center().text_size(px(size)).text_color(if on { t.text } else { t.text2 }).child(name))
        };
        let frame = |on: bool| {
            div().border_2().border_color(if on { t.accent } else { t.stroke }).when(!on, |d| d.hover(move |s| s.border_color(hover)))
        };
        let mut grid = div().flex().flex_wrap().gap(px(10.));
        for (i, (choice, title)) in theme::palettes().into_iter().enumerate() {
            let on = picked == choice;
            let [bg, surface, accent] = swatches.palettes[i];
            let preview = frame(on)
                .w_full()
                .h(px(54.))
                .rounded(px(radius::CONTROL))
                .overflow_hidden()
                .flex()
                .child(div().flex_1().bg(bg))
                .child(div().flex_1().bg(surface))
                .child(div().w(px(22.)).bg(accent));
            grid = grid.child(
                tile(gpui::ElementId::Name(format!("palette-{}", choice.key()).into()), 112., on, text::SWATCH.0, title, preview, t)
                    .on_click(cx.listener(move |s, _, _, cx| s.pick_palette(choice, cx))),
            );
        }
        let mut scenes = div().flex().flex_wrap().gap(px(10.));
        for (i, scene) in Scene::ALL.into_iter().enumerate() {
            let on = picked == Choice::Scene(scene);
            let preview =
                frame(on).w_full().h(px(54.)).p(px(2.)).rounded(px(radius::CONTROL)).child(self.scene_swatch(scene, swatches.pages[i], cx));
            scenes = scenes.child(
                tile(gpui::ElementId::Name(format!("scene-{}", scene.key()).into()), 112., on, text::SWATCH.0, scene.title(), preview, t)
                    .on_click(cx.listener(move |s, _, _, cx| s.pick_palette(Choice::Scene(scene), cx))),
            );
        }
        let mut icons = div().flex().flex_wrap().gap(px(10.));
        for (i, (key, title)) in crate::app_icon::all().into_iter().enumerate() {
            let on = app_icon == key;
            let picture = div()
                .p(px(3.))
                .rounded(px(18.))
                .border_2()
                .border_color(if on { t.accent } else { gpui::transparent_black() })
                .when(!on, |d| d.hover(move |s| s.border_color(hover)))
                .child(gpui::img(app_icon_image(key)).size(px(52.)));
            icons = icons.child(tile(("app-icon", i).into(), 76., on, text::CAPTION.0, title, picture, t).on_click(cx.listener(
                move |_, _, window, cx| {
                    set_prefs(cx, |p| p.app_icon = key.to_string());
                    crate::ui::tray::apply_icon(Some(window.scale_factor()), cx);
                },
            )));
        }
        let (scale_head, scale_slider) = level_parts(
            "scale",
            tr!("Interface size", "Tamanho da interface"),
            scale as f32,
            Range { mark: Some(100.), ..Range::new(70., 180., 5., "%") },
            t,
            |v, cx| set_prefs(cx, |p| p.ui_scale = v as u32),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(self.language_row(t, cx))
            .child(group(tr!("Colour palette", "Paleta de cores"), grid, t))
            .child(group(tr!("Colour themes", "Temas coloridos"), scenes, t).child(caption(
                tr!(
                    "A gradient behind the whole window. Each one comes with a name style (Profile) and an app icon.",
                    "Um gradiente atrás da janela inteira. Cada um vem com um estilo de nome (Perfil) e um ícone do aplicativo."
                ),
                t.text3,
            )))
            .when(matches!(picked, Choice::Scene(_)), |d| {
                d.child(toggle_row(
                    "theme-effects",
                    tr!("Theme effects", "Efeitos do tema"),
                    tr!(
                        "Rain, snow, embers and clouds moving behind the panes. They stop while the window is in the background.",
                        "Chuva, neve, brasas e nuvens se movendo atrás dos painéis. Param quando a janela fica em segundo plano."
                    ),
                    flag!(theme_effects),
                    None,
                    t,
                    cx,
                ))
            })
            .child(group(tr!("App icon", "Ícone do aplicativo"), icons, t))
            .when(picked == Choice::Custom, |d| {
                let names = [tr!("Background", "Fundo"), tr!("Surface", "Superfície"), tr!("Text", "Texto"), tr!("Accent", "Destaque")];
                let mut row = div().flex().gap(px(10.));
                for (i, f) in self.custom.iter().enumerate() {
                    let color = hex(&f.read(cx).text()).map(|c| gpui::rgb(c).into()).unwrap_or(t.well);
                    let open = matches!(self.picking, Some((o, _)) if o == i);
                    let hover = t.text3;
                    let swatch = pressable(("custom-swatch", i), None, t)
                        .flex_none()
                        .size(px(28.))
                        .rounded(px(7.))
                        .when(open, |d| d.border_2().border_color(t.text))
                        .when(!open, |d| d.border_1().border_color(t.stroke_strong).hover(move |s| s.border_color(hover)))
                        .focus_visible(move |s| s.border_2().border_color(ring))
                        .bg(color)
                        .on_click(cx.listener(move |s, _, _, cx| s.toggle_picker(i, cx)));
                    row = row.child(field(names[i], div().flex().items_center().gap(px(6.)).child(swatch).child(f.clone()), t).flex_1());
                }
                let picker = self
                    .picking
                    .map(|(_, hsv)| colour_picker("custom-picker", hsv, cx, |s: &mut Settings, hsv, cx| s.pick_colour(hsv, cx)));
                d.child(row).children(picker)
            })
            .child(
                div().flex().flex_col().gap(px(8.)).child(scale_head).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(
                            icon_button("smaller", "minus", t)
                                .tooltip(tip(tr!("Smaller", "Menor"), t))
                                .on_click(cx.listener(|_, _, _, cx| set_prefs(cx, |p| p.ui_scale = p.ui_scale.saturating_sub(5).max(70)))),
                        )
                        .child(div().flex_1().child(scale_slider))
                        .child(
                            icon_button("bigger", "plus", t)
                                .tooltip(tip(tr!("Bigger", "Maior"), t))
                                .on_click(cx.listener(|_, _, _, cx| set_prefs(cx, |p| p.ui_scale = (p.ui_scale + 5).min(180)))),
                        )
                        .child(
                            button("scale-reset", tr!("Reset", "Redefinir"), Kind::Subtle, t)
                                .on_click(cx.listener(|_, _, _, cx| set_prefs(cx, |p| p.ui_scale = 100))),
                        ),
                ),
            )
            .into_any_element()
    }

    /// A colour theme as its swatch shows it: the gradient, darkened as the page, and its
    /// picture over or under that, drawn small off the main thread the first time.
    fn scene_swatch(&mut self, scene: Scene, page: gpui::Hsla, cx: &mut Context<Self>) -> gpui::Div {
        // Laid out as a window eight times the swatch, so the picture keeps its proportions.
        const SIZE: (f32, f32) = (896., 432.);
        if let std::collections::hash_map::Entry::Vacant(e) = self.scene_previews.entry(scene) {
            e.insert(None);
            let scale = 2;
            cx.spawn(async move |this, cx| {
                let image =
                    cx.background_executor().spawn(async move { crate::ui::scene_fx::draw(scene, SIZE, (112 * scale, 54 * scale)) }).await;
                let _ = this.update(cx, |s, cx| {
                    s.scene_previews.insert(scene, image);
                    cx.notify();
                });
            })
            .detach();
        }
        let spec = scene.spec();
        let picture = self
            .scene_previews
            .get(&scene)
            .cloned()
            .flatten()
            .map(|i| gpui::img(i).absolute().inset_0().size_full().rounded(px(radius::CONTROL - 4.)));
        let (art_under, art_over) = if spec.art_under { (picture, None) } else { (None, picture) };
        div()
            .relative()
            .size_full()
            .rounded(px(radius::CONTROL - 4.))
            .overflow_hidden()
            .child(crate::ui::backdrop::fill(spec.backdrop, 112., 54., cx).rounded(px(radius::CONTROL - 4.)))
            .children(art_under)
            .child(div().absolute().inset_0().rounded(px(radius::CONTROL - 4.)).bg(page))
            .children(art_over)
    }

    fn language_row(&mut self, t: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        use crate::i18n;
        let setting = prefs(cx).language;
        let picked = setting.as_str();
        let choices: Vec<(&'static str, SharedString)> = vec![
            (Language::System.as_str(), tr!("System", "Sistema").into()),
            (Language::En.as_str(), "English".into()),
            (Language::Pt.as_str(), "Português".into()),
        ];
        let hint = if setting == Language::System {
            tr!(
                "Portuguese when Windows is in Portuguese, English otherwise.",
                "Português quando o Windows está em português, inglês nos outros casos."
            )
        } else {
            tr!("Changes the whole window right away.", "Muda a janela inteira na hora.")
        };
        let picker = segmented("language", choices, picked, t, cx, |_, code, _, cx| {
            let language = Language::from(code);
            set_prefs(cx, |p| p.language = language);
            i18n::set(i18n::resolve(language));
            // Text is looked up as it is drawn, so drawing every window again is enough.
            cx.refresh_windows();
        });
        group(tr!("Language", "Idioma"), div().w(px(360.)).child(picker), t).child(caption(hint, t.text3))
    }

    fn sounds_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (sound, soundpad) = (prefs(cx).sound_volume, prefs(cx).soundpad_volume);
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(toggle_row(
                "cues",
                tr!("Voice channel sounds", "Sons do canal de voz"),
                tr!(
                    "Short tones when you connect, when someone joins or leaves, when a stream starts or stops, and when you mute or deafen.",
                    "Toques curtos quando você conecta, quando alguém entra ou sai, quando uma transmissão começa ou para, e quando você silencia o microfone ou o som."
                ),
                flag!(voice_sounds),
                None,
                t,
                cx,
            ))
            .child(toggle_row(
                "mention",
                tr!("Mention sound", "Som de menção"),
                tr!(
                    "A chime when someone @mentions you in a channel you don't have open.",
                    "Um aviso sonoro quando alguém te @menciona num canal que você não está vendo."
                ),
                flag!(mention_sound),
                None,
                t,
                cx,
            ))
            .child(toggle_row(
                "message",
                tr!("New message sound", "Som de nova mensagem"),
                tr!(
                    "A soft tone when someone writes in a channel you aren't looking at. Channels you muted stay quiet.",
                    "Um toque suave quando alguém escreve num canal que você não está vendo. Canais silenciados ficam quietos."
                ),
                flag!(message_sound),
                None,
                t,
                cx,
            ))
            .child(level_slider(
                "sound-volume",
                tr!("Sound effects volume", "Volume dos efeitos sonoros"),
                sound as f32,
                Range::volume(200.),
                t,
                |v, cx| set_prefs(cx, |p| p.sound_volume = v as u32),
            ))
            .child(level_slider(
                "soundpad",
                tr!("Soundboard volume", "Volume do painel de sons"),
                soundpad as f32,
                Range::volume(350.),
                t,
                |v, cx| set_prefs(cx, |p| p.soundpad_volume = v as u32),
            ))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        button("test-join", tr!("Play the join sound", "Tocar o som de entrada"), Kind::Standard, t)
                            .on_click(|_, _, cx| audio::cue(audio::Cue::Join, cue_volume(cx))),
                    )
                    .child(
                        button("test-mention", tr!("Play the mention sound", "Tocar o som de menção"), Kind::Standard, t)
                            .on_click(|_, _, cx| audio::cue(audio::Cue::Mention, cue_volume(cx))),
                    ),
            )
            .into_any_element()
    }

    fn hotkeys_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if let Some(why) = hotkeys::unavailable(cx) {
            return div().flex().flex_col().gap(px(18.)).child(body(why, t.text2)).into_any_element();
        }
        let server = self.session.read(cx).api.base();
        let mut list = div().flex().flex_col().gap(px(10.));
        let rows = [
            (HotkeyAction::Mute, "hotkey-mute", tr!("Mute or unmute", "Silenciar ou reativar o microfone")),
            (HotkeyAction::Deafen, "hotkey-deafen", tr!("Deafen or undeafen", "Desativar ou reativar o som")),
            (HotkeyAction::Overlay, "hotkey-overlay", tr!("Show or hide the overlay", "Mostrar ou esconder a sobreposição")),
            (HotkeyAction::Replay, "hotkey-replay", tr!("Save a replay of your share", "Salvar um clipe do seu compartilhamento")),
            (HotkeyAction::Ink, "hotkey-ink", tr!("Clear the drawings on your share", "Limpar os rabiscos na sua tela")),
        ];
        for (action, id, what) in rows {
            let combo = Combo::parse(prefs(cx).hotkey(&server, action));
            let problem = combo.and(hotkeys::failure(action, cx));
            let (s1, s2) = (server.clone(), server.clone());
            let controls = div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(match combo {
                    Some(c) => hotkeys::keys(&c.keycaps(), t),
                    None => mono(tr!("Not set", "Sem atalho"), t.text3),
                })
                .child(
                    button(id, if combo.is_some() { tr!("Change", "Trocar") } else { tr!("Set", "Definir") }, Kind::Standard, t)
                        .on_click(move |_, window, cx| hotkeys::edit(action, what, s1.clone(), window, cx)),
                )
                .when(combo.is_some(), |d| {
                    d.child(
                        button((id, 1usize), tr!("Clear", "Limpar"), Kind::Subtle, t)
                            .on_click(move |_, _, cx| hotkeys::bind(action, &s2, "", cx)),
                    )
                });
            list = list.child(
                card(t)
                    .px(px(14.))
                    .py(px(12.))
                    .border_color(if problem.is_some() { t.critical.opacity(0.5) } else { t.stroke })
                    .child(setting_row(what, problem.map(|f| caption(f.message(), t.critical)), controls, t)),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .child(body(
                if cfg!(target_os = "macos") {
                    tr!(
                        "These work anywhere, even while a game has focus, and only while you are in a call. A combination bound here is taken from every other app while Ciranda is open, so use Cmd, Option or Ctrl, or an F-key.",
                        "Funcionam em qualquer lugar, até com um jogo em primeiro plano, e só enquanto você está em uma chamada. Uma combinação definida aqui deixa de funcionar nos outros apps enquanto Ciranda estiver rodando, então use Cmd, Option ou Ctrl, ou uma tecla F."
                    )
                } else {
                    tr!(
                        "These work anywhere, even while a game has focus, and only while you are in a call. A combination bound here is taken from every other program while Ciranda is open, so use Ctrl or Alt, or an F-key.",
                        "Funcionam em qualquer lugar, até com um jogo em primeiro plano, e só enquanto você está em uma chamada. Uma combinação definida aqui deixa de funcionar nos outros programas enquanto Ciranda estiver rodando, então use Ctrl ou Alt, ou uma tecla F."
                    )
                },
                t.text2,
            ))
            .when_some(crate::hotkeys::caveat(), |d, c| d.child(caption(c, t.caution)))
            .child(list)
            .child(caption(
                tr!(
                    "To give a soundboard sound a hotkey, right-click it in the soundboard.",
                    "Para dar um atalho a um som do painel, clique nele com o botão direito no painel de sons."
                ),
                t.text3,
            ))
            .into_any_element()
    }

    fn in_game_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let p = prefs(cx);
        let (share_activity, overlay, replay, replay_seconds, corner) =
            (p.share_activity, p.overlay_enabled, p.replay_enabled, p.replay_seconds, p.overlay_corner);
        let replay_keys = Combo::parse(p.hotkey("", HotkeyAction::Replay)).map(|c| c.keycaps().join(" + "));
        let corners = [
            (OverlayCorner::TopLeft, tr!("Top left", "Em cima, à esquerda")),
            (OverlayCorner::TopRight, tr!("Top right", "Em cima, à direita")),
            (OverlayCorner::BottomLeft, tr!("Bottom left", "Embaixo, à esquerda")),
            (OverlayCorner::BottomRight, tr!("Bottom right", "Embaixo, à direita")),
        ];
        let lengths: Vec<(u32, SharedString)> = [15u32, 30, 60].into_iter().map(|s| (s, format!("{s} s").into())).collect();
        let heading = |name: &'static str| div().pt(px(6.)).child(label(name, t));
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(heading(tr!("Playing now", "Jogando agora")))
            .child(toggle_row(
                "share-activity",
                tr!("Show what I'm playing", "Mostrar o que estou jogando"),
                tr!(
                    "The game you have open shows beside your name, as \"Playing VALORANT\", found among the programs running on this computer. Only its name leaves the computer, and it also counts in your server's year in review.",
                    "O jogo que você está jogando aparece ao lado do seu nome, como \"Jogando VALORANT\", achado entre os programas abertos neste computador. Só o nome dele sai do computador, e ele também entra na Retrospectiva do servidor."
                ),
                flag!(share_activity),
                Some(crate::activity::announce),
                t,
                cx,
            ))
            .when_some(crate::activity::current(cx), |d, game| {
                d.child(caption(
                    if share_activity {
                        trf!("Now: {}", "Agora: {}", game)
                    } else {
                        trf!("Now: {} (not shown)", "Agora: {} (não aparece)", game)
                    },
                    t.text3,
                ))
            })
            .child(heading(tr!("Overlay", "Sobreposição")))
            .child(toggle_row(
                "overlay",
                tr!("Show who is in the call over games", "Mostrar quem está na call por cima dos jogos"),
                tr!(
                    "A list in a corner of the screen you play on, lit while each person talks. Clicks go through it, and your screen share doesn't show it. Works over games in a window or borderless full screen, not exclusive full screen.",
                    "Uma lista num canto da tela em que você joga, acesa enquanto cada pessoa fala. Os cliques passam por ela, e seu compartilhamento de tela não a mostra. Funciona com jogos em janela ou em tela cheia sem bordas, não em tela cheia exclusiva."
                ),
                flag!(overlay_enabled),
                Some(crate::ui::game_overlay::sync),
                t,
                cx,
            ))
            .when(overlay, |d| {
                d.child(field(
                    tr!("Corner", "Canto"),
                    div().w(px(260.)).child(select(
                        "overlay-corner",
                        corner.as_str(),
                        corners.iter().map(|(k, l)| (k.as_str().to_string(), l.to_string())).collect(),
                        corners[0].1,
                        t,
                        cx,
                        |_, corner, cx| {
                            set_prefs(cx, |p| p.overlay_corner = OverlayCorner::from(corner.as_str()));
                            crate::ui::game_overlay::sync(cx);
                        },
                    )),
                    t,
                ))
                .child(toggle_row(
                    "overlay-speaking",
                    tr!("Only who is talking", "Só quem está falando"),
                    tr!("The list shows people only while they speak.", "A lista mostra as pessoas só enquanto elas falam."),
                    flag!(overlay_only_speaking),
                    Some(crate::ui::game_overlay::sync),
                    t,
                    cx,
                ))
            })
            .child(heading(tr!("Replays", "Clipes")))
            .child(toggle_row(
                "replay",
                tr!("Keep the last seconds of your screen share", "Guardar os últimos segundos do seu compartilhamento"),
                tr!(
                    "While you share, what you send is also recorded by the graphics card, a few seconds at a time, the oldest thrown away. A hotkey saves it to Videos\\Ciranda, small enough to send in the chat.",
                    "Enquanto você compartilha, o que você envia também é gravado pela placa de vídeo, poucos segundos por vez, e o mais antigo é descartado. Um atalho salva em Vídeos\\Ciranda, pequeno o bastante para mandar no chat."
                ),
                flag!(replay_enabled),
                None,
                t,
                cx,
            ))
            .when(replay, |d| {
                d.child(field(
                    tr!("Replay length", "Duração do clipe"),
                    div().w(px(260.)).child(segmented("replay-length", lengths, replay_seconds, t, cx, |_, s, _, cx| {
                        set_prefs(cx, |p| p.replay_seconds = s)
                    })),
                    t,
                ))
                .child(caption(
                    match &replay_keys {
                        Some(k) => trf!("Save one with {} while you share.", "Salve um com {} enquanto compartilha.", k),
                        None => tr!(
                            "Give \"Save a replay\" a hotkey under Hotkeys, or use the button on your share.",
                            "Dê um atalho a \"Salvar um clipe\" em Atalhos globais, ou use o botão no seu compartilhamento."
                        )
                        .to_string(),
                    },
                    t.text3,
                ))
            })
            .child(heading(tr!("Drawing", "Rabiscos")))
            .child(toggle_row(
                "ink",
                tr!("Show others' drawings over your screen", "Mostrar os rabiscos dos outros na sua tela"),
                tr!(
                    "People watching your share can draw on it; you see their strokes over what you share, and they fade after a few seconds. To draw on someone's share, turn on the pen on it.",
                    "Quem assiste seu compartilhamento pode rabiscar nele; você vê os traços por cima do que compartilha, e eles somem depois de alguns segundos. Para rabiscar na tela de alguém, ligue o lápis nela."
                ),
                flag!(ink_enabled),
                None,
                t,
                cx,
            ))
            .into_any_element()
    }

    fn advanced_section(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let cache = prefs(cx).media_cache_mb;
        let hardware = Flag {
            get: |p| p.hardware_encoding != HardwareEncoding::Off,
            set: |p, on| p.hardware_encoding = if on { HardwareEncoding::Auto } else { HardwareEncoding::Off },
        };
        div()
            .flex()
            .flex_col()
            .gap(px(18.))
            .when(cfg!(windows), |d| {
                d.child(toggle_row(
                    "close-to-tray",
                    tr!("Close to the tray", "Fechar para a bandeja"),
                    tr!(
                        "Closing the window keeps Ciranda running by the clock, calls included. Quit from its icon there.",
                        "Fechar a janela deixa Ciranda rodando ao lado do relógio, inclusive em chamadas. Para fechar de vez, use o ícone ali."
                    ),
                    flag!(close_to_tray),
                    None,
                    t,
                    cx,
                ))
            })
            .child(toggle_row(
                "hw",
                tr!("Encode on the graphics card", "Codificar na placa de vídeo"),
                tr!(
                    "Uses the GPU's video encoder for cameras and screens when it has one. Turn it off if shares stutter or fail.",
                    "Usa o codificador de vídeo da placa para câmeras e telas, quando ela tem um. Desligue se as transmissões travarem ou falharem."
                ),
                hardware,
                Some(|cx| crate::media::rtc::set_hardware_encoding(prefs(cx).hardware_encoding != HardwareEncoding::Off)),
                t,
                cx,
            ))
            .child(
                level_slider(
                    "cache",
                    tr!("Picture and file cache", "Cache de imagens e arquivos"),
                    cache as f32,
                    Range::new(64., 4096., 64., " MB"),
                    t,
                    |v, cx| set_prefs(cx, |p| p.media_cache_mb = v as u64),
                )
                .child(caption(
                        tr!(
                            "Avatars, emoji and attachments are kept on disk so they load once. Takes effect next time you connect.",
                            "Avatares, emojis e anexos ficam guardados no disco para carregar uma vez só. Vale a partir da próxima conexão."
                        ),
                        t.text3,
                    )),
            )
            .child(self.connection_test(t, cx))
            .child(crate::ui::updates::settings_row(t, cx))
            .child(caption(
                trf!(
                    "Ciranda {} · settings in {}",
                    "Ciranda {} · configurações em {}",
                    env!("CARGO_PKG_VERSION"),
                    crate::core::settings::data_dir().display()
                ),
                t.text3,
            ))
            .into_any_element()
    }

    fn connection_test(&mut self, t: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let mut steps = div().flex().flex_col().gap(px(6.));
        for s in &self.test_steps {
            let (glyph, color) = match s.ok {
                Some(true) => ("check", t.success),
                Some(false) => ("close", t.critical),
                None => ("clock", t.text3),
            };
            steps = steps.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(icon(glyph, 15., color))
                    .child(div().flex_1().child(body(s.name, t.text)))
                    .child(div().max_w(px(300.)).truncate().child(mono(s.detail.clone(), t.text3))),
            );
        }
        let run = button(
            "run-test",
            if self.testing { tr!("Testing…", "Testando…") } else { tr!("Run the test", "Fazer o teste") },
            Kind::Standard,
            t,
        )
        .when(self.testing, inert)
        .on_click(cx.listener(|s, _, _, cx| s.run_test(cx)));
        card(t)
            .gap(px(10.))
            .p(px(14.))
            .child(setting_row(
                tr!("Test the connection", "Testar a conexão"),
                Some(caption(
                    tr!(
                        "Walks the path a share takes with a tiny test stream, and says where it breaks if it does.",
                        "Manda um pequeno vídeo de teste pelo mesmo caminho de uma transmissão e mostra onde falha, se falhar."
                    ),
                    t.text2,
                )),
                run,
                t,
            ))
            .when(!self.test_steps.is_empty(), |d| d.child(steps))
            .when_some(self.test_outcome.clone(), |d, o| d.child(callout(if o.ok { t.success } else { t.caution }, None, o.verdict, t)))
            .into_any_element()
    }
}

/// A switch with its title, a row of its own; what it does shows on hover.
fn toggle_row(
    id: &'static str,
    title_text: &'static str,
    hint: &'static str,
    flag: Flag,
    then: Option<fn(&mut App)>,
    t: &Theme,
    cx: &mut Context<Settings>,
) -> gpui::Stateful<gpui::Div> {
    let ring = t.accent_text;
    pressable(id, Some(t.layer_hover), t)
        .flex()
        .items_center()
        .gap(px(16.))
        .px(px(14.))
        .py(px(12.))
        .rounded(px(radius::CARD))
        .bg(t.layer)
        .border_1()
        .border_color(t.stroke)
        .focus_visible(move |s| s.border_color(ring))
        .tooltip(tip(hint, t))
        .child(div().flex_1().min_w(px(0.)).child(body(title_text, t.text)))
        .child(switch((flag.get)(prefs(cx)), t))
        .on_click(cx.listener(move |_, _, _, cx| {
            set_prefs(cx, |p| (flag.set)(p, !(flag.get)(p)));
            if let Some(then) = then {
                then(cx);
            }
            cx.notify();
        }))
}

/// Noise suppression off, the classic one or Ciranda's, in one row: Ciranda's wears the icon's
/// colours.
fn noise_row((on, kind): (bool, NoiseSuppressor), t: &Theme, cx: &mut Context<Settings>) -> gpui::Div {
    let picked = match (on, kind) {
        (false, _) => None,
        (true, kind) => Some(kind),
    };
    let (blue, violet): (gpui::Hsla, gpui::Hsla) = (gpui::rgb(0x5b8cff).into(), gpui::rgb(0xa07cff).into());
    let choices = vec![
        Segment::new(None, tr!("Off", "Desligada"))
            .tip(tr!("Everything the microphone hears is sent.", "Tudo o que o microfone capta é enviado.")),
        Segment::new(Some(NoiseSuppressor::Classic), tr!("Traditional", "Tradicional")).tip(tr!(
            "Steady noise like fans and hum; light on the processor.",
            "Ruídos constantes, como ventilador e zumbido; quase não pesa."
        )),
        Segment::new(Some(NoiseSuppressor::Neural), "Ciranda")
            .tip(tr!(
                "Keyboards, dogs and anything sudden too; adds 30 ms.",
                "Teclado, cachorro e barulhos repentinos também; acrescenta 30 ms."
            ))
            .glyph("sparkles")
            .colours(blue, violet),
    ];
    let picker = segmented("noise-kind", choices, picked, t, cx, |_, kind, _, cx| {
        set_prefs(cx, |p| {
            p.noise_suppression = kind.is_some();
            if let Some(kind) = kind {
                p.noise_suppressor = kind;
            }
        });
        apply_mic_prefs(cx);
        cx.notify();
    })
    .flex_none();
    card(t).px(px(14.)).py(px(12.)).child(
        setting_row(
            tr!("Noise suppression", "Supressão de ruído"),
            Some(caption(tr!("Takes the background noise out of your microphone.", "Tira o ruído de fundo do seu microfone."), t.text2)),
            picker,
            t,
        )
        .gap(px(16.)),
    )
}

impl Settings {
    /// A section's way in, down the rail.
    fn nav(
        &self,
        section: Section,
        me: &crate::core::types::User,
        me_img: Option<std::sync::Arc<gpui::RenderImage>>,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on = self.section == section;
        pressable(section.id(), (!on).then_some(t.layer_hover), t)
            .relative()
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(38.))
            .px(px(12.))
            .rounded(px(radius::CONTROL))
            .when(on, |d| {
                d.bg(t.layer_hover).child(div().absolute().left(px(0.)).top(px(11.)).w(px(3.)).h(px(16.)).rounded(px(2.)).bg(t.accent))
            })
            .child(match section.glyph() {
                Some(g) => icon(g, 16., if on { t.text } else { t.text2 }),
                None => avatar(me.name(), me_img, 18., None),
            })
            .child(
                div()
                    .text_size(px(text::NAME.0))
                    .font_weight(if on { gpui::FontWeight::SEMIBOLD } else { gpui::FontWeight::NORMAL })
                    .text_color(if on { t.text } else { t.text2 })
                    .child(section.nav_label()),
            )
            .on_click(cx.listener(move |s, _, _, cx| s.enter(section, cx)))
    }
}

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = current();
        // Your own picture stands in for the profile's icon.
        let me = self.session.read(cx).me().clone();
        let me_img = self.session.read(cx).avatar(me.id);
        let body_el = match self.section {
            Section::Profile => self.profile_section(&t, cx),
            Section::Voice => self.voice_section(&t, cx),
            Section::Camera => self.camera_section(&t, cx),
            Section::Appearance => self.appearance_section(&t, cx),
            Section::Sounds => self.sounds_section(&t, cx),
            Section::Hotkeys => self.hotkeys_section(&t, cx),
            Section::InGame => self.in_game_section(&t, cx),
            Section::Privacy => self.privacy_section(&t, cx),
            Section::Advanced => self.advanced_section(&t, cx),
        };
        let heading = self.section.heading();
        let mut rail = div()
            .w(px(210.))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .p(px(12.))
            .bg(t.layer)
            .border_r_1()
            .border_color(t.stroke)
            .child(div().px(px(10.)).pt(px(6.)).pb(px(12.)).child(title(tr!("Settings", "Configurações"), t.text)));
        for section in Section::ALL {
            rail = rail.child(self.nav(section, &me, me_img.clone(), &t, cx));
            // Your profile apart from the computer's settings.
            if section == Section::Profile {
                rail = rail.child(div().mx(px(10.)).my(px(6.)).h(px(1.)).bg(t.stroke));
            }
        }
        dialog_card(&t, DIALOG_W)
            .track_focus(&self.focus)
            .h(Settings::size(window).height)
            .flex_row()
            .child(rail.child(div().flex_1()).child(
                div().px(px(10.)).pb(px(6.)).child(caption(tr!("Changes apply right away.", "As mudanças valem na hora."), t.text3)),
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px(px(24.))
                            .pt(px(20.))
                            .pb(px(6.))
                            .child(title(heading, t.text))
                            .child(
                                icon_button("settings-close", "close", &t)
                                    .tooltip(tip(tr!("Close (Esc)", "Fechar (Esc)"), &t))
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismiss))),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-body")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .px(px(24.))
                            .pt(px(10.))
                            .pb(px(24.))
                            // A section comes in with a short fade and rise instead of popping.
                            .child(div().child(body_el).with_animation(
                                gpui::ElementId::Name(heading.into()),
                                gpui::Animation::new(Duration::from_millis(160)).with_easing(gpui::ease_out_quint()),
                                |d, p| d.opacity(p).relative().top(px(6. * (1. - p))),
                            )),
                    ),
            )
    }
}

pub fn _slot(_: &FrameSlot) {}

/// An app icon's picture for the picker, made once.
fn app_icon_image(key: &'static str) -> std::sync::Arc<gpui::Image> {
    thread_local! {
        static MADE: std::cell::RefCell<std::collections::HashMap<&'static str, std::sync::Arc<gpui::Image>>> = Default::default();
    }
    MADE.with(|m| {
        m.borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let svg = crate::app_icon::svg(key).unwrap_or_default();
                std::sync::Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Svg, svg.into_bytes()))
            })
            .clone()
    })
}
