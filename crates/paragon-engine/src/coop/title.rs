//! Multiplayer on the PC title screen. All artwork, fonts and hit areas come
//! from the installed title movie. Menu clicks can only launch fixed sibling programs.
use bevy::prelude::*;
use paragon_gui::patch::{self as swf, Op, Placement, Value, do_op, function, join, push};
use paragon_gui::player::{ExternalValue as Val, Gui};
use std::io;
use std::process::Command;

const PANEL: &str = "StartMenu.ms_StartMenuButtons";
const ORIGINAL: [&str; 10] = [
    "ResumeButton",
    "NewGameButton",
    "LoadGameButton",
    "DownloadableContentButton",
    "ModuleButton",
    "ScreenshotsButton",
    "OptionsButton",
    "PluginSettingsButton",
    "CreditsButton",
    "QuitButton",
];
const ROWS: [(&str, &str); 5] = [
    ("MultiplayerButton", "Multiplayer"),
    ("CoopHostButton", "Host Game"),
    ("CoopJoinButton", "Join Game"),
    ("CoopPairButton", "Test on One PC"),
    ("CoopBackButton", "Back"),
];

fn root() -> Vec<u8> {
    join(&[push(&[Value::text("_root")]), do_op(Op::GetVariable)])
}

/// Add sibling instances of the menu's existing push button. The only notification
/// from the movie is a fixed ID written by each button's normal activation callback.
pub(crate) fn patch(movie: &[u8]) -> Option<Vec<u8>> {
    if std::env::var_os("PARAGON_COOP_JOIN").is_some() {
        return None;
    }
    let first = swf::find_instance(movie, "ResumeButton")?;
    let second = swf::find_instance(movie, "NewGameButton")?;
    let quit = swf::find_instance(movie, "QuitButton")?;
    if first.sprite != second.sprite || first.sprite != quit.sprite || first.character != second.character {
        return None;
    }
    let spacing = second.y.checked_sub(first.y)?.max(1);
    let mut placements = Vec::new();
    let mut wire = Vec::new();
    for (i, &(name, _)) in ROWS.iter().enumerate() {
        let y = if i == 0 {
            first.y.checked_sub(spacing)?
        } else {
            quit.y.checked_sub(spacing.checked_mul((ROWS.len() - 1 - i) as i32)?)?
        };
        placements.push(Placement {
            name: name.into(),
            character: first.character,
            depth: first.deepest.checked_add(1 + i as u16)?,
            x: first.x,
            y,
        });
        // StartMenu.ms_StartMenuButtons[name].SetButtonAction(function () {
        //     _root.paragonChoice = name;
        // });
        wire.extend(join(&[
            function(&join(&[
                root(),
                push(&[Value::text("paragonChoice"), Value::text(name)]),
                do_op(Op::SetMember),
            ])),
            push(&[Value::Integer(1), Value::text("StartMenu")]),
            do_op(Op::GetVariable),
            push(&[Value::text("ms_StartMenuButtons")]),
            do_op(Op::GetMember),
            push(&[Value::text(name)]),
            do_op(Op::GetMember),
            push(&[Value::text("SetButtonAction")]),
            do_op(Op::CallMethod),
            do_op(Op::Pop),
        ]));
    }
    let placed = swf::place_in_sprite(movie, first.sprite, &placements)?;
    swf::append_do_action(
        &placed,
        &join(&[
            root(),
            push(&[Value::text("paragonWireButtons")]),
            function(&wire),
            do_op(Op::SetMember),
        ]),
    )
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Action {
    Host,
    Join,
    Pair,
}

impl Action {
    fn launcher(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Host => ("companion-host", None),
            Self::Join => ("companion-join", None),
            Self::Pair => ("companion-host", Some("--pair")),
        }
    }

    fn launch(self) -> io::Result<()> {
        let (stem, arg) = self.launcher();
        let executable = std::env::current_exe()?.with_file_name(format!("{stem}{}", std::env::consts::EXE_SUFFIX));
        if !executable.is_file() {
            return Err(io::Error::other("Missing co-op launcher"));
        }
        let mut command = Command::new(executable);
        command.args(arg);
        paragon_coop::launch::prepare_title_launcher(&mut command);
        // The launcher needs an interactive console for the save or private invitation.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x10;
            command.creation_flags(CREATE_NEW_CONSOLE);
        }
        command.spawn().map(|_| ())
    }
}

#[derive(Default)]
pub(crate) struct Menu {
    submenu: bool,
    visible: Vec<String>,
    simulated: bool,
    leaving: bool,
}

impl Menu {
    fn show(&mut self, gui: &mut Gui, submenu: bool) {
        self.submenu = submenu;
        if submenu {
            self.visible = ORIGINAL
                .iter()
                .map(|name| format!("{PANEL}.{name}._visible"))
                .filter(|path| gui.get_variable(path) == Val::Bool(true))
                .collect();
            for path in &self.visible {
                gui.set_variable(path, Val::Bool(false));
            }
        } else {
            for path in self.visible.drain(..) {
                gui.set_variable(&path, Val::Bool(true));
            }
        }
        for (i, (name, label)) in ROWS.iter().enumerate() {
            let path = format!("{PANEL}.{name}");
            let visible = (i != 0) == submenu;
            gui.set_variable(&format!("{path}._visible"), Val::Bool(visible));
            if visible {
                gui.invoke(&path, "SetText", &[Val::String((*label).into())]);
            }
        }
    }

    pub(crate) fn update(&mut self, gui: &mut Gui, world: &mut World) {
        if self.leaving
            || world.contains_resource::<super::Hosting>()
            || gui.get_variable("StartMenu.ms_StartMenuButtons._visible") != Val::Bool(true)
        {
            return;
        }
        let primary = "StartMenu.ms_StartMenuButtons.MultiplayerButton";
        if !gui.resolves(primary) {
            return;
        }
        if gui.get_variable(&format!("{primary}.paragonReady")) != Val::Bool(true) {
            self.visible.clear();
            gui.invoke("_root", "paragonWireButtons", &[]);
            gui.set_variable(&format!("{primary}.paragonReady"), Val::Bool(true));
            self.show(gui, false);
        }
        let screenshot = crate::settings::Settings::in_world(world).startup.screenshot.is_some();
        if screenshot
            && !self.simulated
            && std::env::var("PARAGON_COOP_TEST_TITLE").as_deref() == Ok("1")
            && matches!(gui.get_variable("StartMenu.ms_StartMenuButtons.QuitButton._alpha"), Val::Number(v) if v >= 98.0)
        {
            self.simulated = true;
            gui.invoke(primary, "SimulateButtonPush", &[]);
        }
        let choice = match gui.get_variable("_root.paragonChoice") {
            Val::String(s) if !s.is_empty() => {
                gui.set_variable("_root.paragonChoice", Val::String(String::new()));
                s
            }
            _ if self.submenu
                && world
                    .get_resource::<ButtonInput<KeyCode>>()
                    .is_some_and(|k| k.just_pressed(KeyCode::Escape)) =>
            {
                "CoopBackButton".into()
            }
            _ => return,
        };
        match (self.submenu, choice.as_str()) {
            (false, "MultiplayerButton") => {
                self.show(gui, true);
                if screenshot {
                    eprintln!("NATIVE multiplayer choices open");
                }
            }
            (true, "CoopBackButton") => self.show(gui, false),
            (true, button) if !screenshot => {
                let action = match button {
                    "CoopHostButton" => Action::Host,
                    "CoopJoinButton" => Action::Join,
                    "CoopPairButton" => Action::Pair,
                    _ => return,
                };
                match action.launch() {
                    Ok(()) => {
                        self.leaving = true;
                        world.write_message(AppExit::Success);
                    }
                    Err(error) => {
                        warn!("Cannot launch {action:?}: {error}");
                        gui.invoke(
                            &format!("{PANEL}.{button}"),
                            "SetText",
                            &[Val::String("Check launcher files".into())],
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn multiplayer_buttons_only_start_the_sibling_launchers() {
    assert_eq!(Action::Host.launcher(), ("companion-host", None));
    assert_eq!(Action::Join.launcher(), ("companion-join", None));
    assert_eq!(Action::Pair.launcher(), ("companion-host", Some("--pair")));
}
