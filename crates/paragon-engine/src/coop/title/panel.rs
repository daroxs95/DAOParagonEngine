//! Multiplayer is a page in the title movie. Stock Options artwork, the
//! original font library and the normal Scaleform click/hover path are shared.
use paragon_gui::patch::{self as swf, Op, Value, do_op, function, join, push};
use paragon_gui::player::{ExternalValue as Val, Gui};

pub(super) const ROWS: usize = 6;
pub(super) const ROOT: &str = "_root.ParagonLobby";
const TABS: [&str; 3] = ["Host Game", "Find Game", "Test on One PC"];
const FOOTER: [&str; 2] = ["Action", "Back"];
const TOOLS: [&str; 3] = ["Previous", "Next", "Refresh"];
const GOLD: &str = "E3CA85";
const PALE: &str = "FFF2CE";
const INK: &str = "DDD0B3";

#[derive(Default, PartialEq, Clone)]
pub(super) struct Screen {
    pub tab: usize,
    pub list: bool,
    pub filter: String,
    pub rows: Vec<(String, String)>,
    pub selected: Option<usize>,
    pub page: usize,
    pub pages: usize,
    pub empty: String,
    pub headline: String,
    pub detail: String,
    pub note: String,
    pub action: String,
    pub back: String,
    pub busy: bool,
}

fn root() -> Vec<u8> {
    join(&[push(&[Value::text("_root")]), do_op(Op::GetVariable)])
}

// Only fixed control IDs enter the bytecode. All user-facing content is
// passed separately as text, never as ActionScript or a variable path.
pub(super) fn wire(movie: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    let controls = (0..TABS.len())
        .map(|i| format!("Tab{i}"))
        .chain(FOOTER.into_iter().map(String::from))
        .chain(TOOLS.into_iter().map(String::from))
        .chain((0..ROWS).map(|i| format!("Row{i}")));
    for id in controls {
        let clip = || {
            join(&[
                root(),
                push(&[Value::text("ParagonLobby")]),
                do_op(Op::GetMember),
                push(&[Value::text(&id)]),
                do_op(Op::GetMember),
            ])
        };
        let choose = function(&join(&[
            root(),
            push(&[Value::text("paragonChoice"), Value::text(&id)]),
            do_op(Op::SetMember),
        ]));
        if id.starts_with("Row") || TOOLS.contains(&id.as_str()) {
            body.extend(join(&[
                clip(),
                push(&[Value::text("onRelease")]),
                choose,
                do_op(Op::SetMember),
            ]));
            for (event, alpha) in [("onRollOver", 100), ("onRollOut", 0), ("onReleaseOutside", 0)] {
                let glow = function(&join(&[
                    clip(),
                    push(&[Value::text("Hover")]),
                    do_op(Op::GetMember),
                    push(&[Value::text("_alpha"), Value::Integer(alpha)]),
                    do_op(Op::SetMember),
                ]));
                body.extend(join(&[clip(), push(&[Value::text(event)]), glow, do_op(Op::SetMember)]));
            }
        } else {
            body.extend(join(&[
                choose,
                push(&[Value::Integer(1)]),
                clip(),
                push(&[Value::text("SetButtonAction")]),
                do_op(Op::CallMethod),
                do_op(Op::Pop),
            ]));
        }
    }
    swf::append_do_action(
        movie,
        &join(&[
            root(),
            push(&[Value::text("paragonWirePanel")]),
            function(&body),
            do_op(Op::SetMember),
        ]),
    )
}

fn pos(gui: &mut Gui, path: &str, x: f64, y: f64) {
    gui.set_variable(&format!("{path}._x"), Val::Number(x));
    gui.set_variable(&format!("{path}._y"), Val::Number(y));
}
fn size(gui: &mut Gui, path: &str, w: f64, h: f64) {
    gui.set_variable(&format!("{path}._width"), Val::Number(w));
    gui.set_variable(&format!("{path}._height"), Val::Number(h));
}
fn show(gui: &mut Gui, path: &str, on: bool) {
    gui.set_variable(&format!("{path}._visible"), Val::Bool(on));
}
fn attach(gui: &mut Gui, parent: &str, asset: &str, name: &str, depth: i32, x: f64, y: f64) -> String {
    let mut args = vec![Val::String(name.into()), Val::Number(depth.into())];
    let method = if asset.is_empty() {
        "createEmptyMovieClip"
    } else {
        args.insert(0, Val::String(asset.into()));
        "attachMovie"
    };
    gui.invoke(parent, method, &args);
    let path = format!("{parent}.{name}");
    pos(gui, &path, x, y);
    path
}
fn rect(gui: &mut Gui, path: &str, x: f64, y: f64, w: f64, h: f64, color: u32, alpha: f64) {
    gui.invoke(path, "beginFill", &[Val::Number(color.into()), Val::Number(alpha)]);
    for (m, a, b) in [
        ("moveTo", x, y),
        ("lineTo", x + w, y),
        ("lineTo", x + w, y + h),
        ("lineTo", x, y + h),
        ("lineTo", x, y),
    ] {
        gui.invoke(path, m, &[Val::Number(a), Val::Number(b)]);
    }
    gui.invoke(path, "endFill", &[]);
}

fn hit(gui: &mut Gui, parent: &str, name: &str, depth: i32, x: f64, y: f64, w: f64, h: f64) -> String {
    let path = attach(gui, parent, "", name, depth, x, y);
    rect(gui, &path, 0., 0., w, h, 0x000000, 1.);
    let hover = attach(gui, &path, "", "Hover", 1, 0., 0.);
    rect(gui, &hover, 0., 0., w, h, 0xfbc972, 16.);
    gui.set_variable(&format!("{hover}._alpha"), Val::Number(0.));
    path
}

fn escaped(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn label(
    gui: &mut Gui,
    parent: &str,
    name: &str,
    depth: i32,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    size_px: i32,
    color: &str,
    align: &str,
    content: &str,
) {
    let path = attach(gui, parent, "DescriptionText", name, depth, x, y);
    let field = format!("{path}.TextField");
    size(gui, &field, w, h);
    for (k, v) in [
        ("html", true),
        ("selectable", false),
        ("wordWrap", true),
        ("multiline", true),
    ] {
        gui.set_variable(&format!("{field}.{k}"), Val::Bool(v));
    }
    let html = format!(
        r##"<P ALIGN="{align}"><FONT FACE="$TitleFont" SIZE="{size_px}" COLOR="#{color}">{}</FONT></P>"##,
        escaped(content)
    );
    gui.set_variable(&format!("{field}.htmlText"), Val::String(html));
}

pub(super) fn create(gui: &mut Gui) {
    let root = attach(gui, "_root", "", "ParagonLobby", 12500, 0., 0.);
    let shade = attach(gui, &root, "TempBackground2", "Shade", 1, -1536., -768.);
    size(gui, &shade, 4096., 2304.);
    attach(gui, &root, "header_m2", "Banner", 2, 379.6, 8.5);
    attach(gui, &root, "header_txt_m", "Title", 3, 617., 25.);
    let bg = attach(gui, &root, "ParagonPanel", "Panel", 4, 27., 89.);
    if gui.resolves(&bg) {
        size(gui, &bg, 968., 621.);
    } else {
        rect(gui, &root, 33., 91., 958., 615., 0x120f0b, 96.);
    }
    for i in 0..3 {
        let x = 40. + i as f64 * 196.;
        let name = format!("Tab{i}");
        let button = attach(gui, &root, "ParagonTab", &name, 10 + i, x, 63.);
        if !gui.resolves(&button) {
            attach(gui, &root, "PushButtonText", &name, 10 + i, x, 63.);
        }
    }
    attach(gui, &root, "ArrowButton", "Action", 20, 488.5, 705.5);
    attach(gui, &root, "ArrowButton_Backward", "Back", 21, 728.5, 705.5);
    for i in 0..ROWS {
        let row = hit(
            gui,
            &root,
            &format!("Row{i}"),
            30 + i as i32,
            74.,
            236. + i as f64 * 54.,
            428.,
            52.,
        );
        let bar = attach(gui, &row, "", "Selected", 2, 0., 0.);
        rect(gui, &bar, 0., 0., 428., 52., 0x946631, 59.);
        rect(gui, &bar, 0., 0., 3., 52., 0xf6d88c, 95.);
        rect(gui, &row, 0., 51., 428., 1., 0xc3a068, 32.);
    }
    for (i, (x, w)) in [(74., 115.), (387., 115.), (386., 116.)].into_iter().enumerate() {
        hit(
            gui,
            &root,
            TOOLS[i],
            40 + i as i32,
            x,
            if i == 2 { 181. } else { 582. },
            w,
            35.,
        );
    }
    show(gui, ROOT, false);
}

pub(super) fn hide(gui: &mut Gui) {
    show(gui, ROOT, false);
}

pub(super) fn draw(gui: &mut Gui, s: &Screen) {
    show(gui, ROOT, true);
    gui.invoke(
        &format!("{ROOT}.Title"),
        "SetText",
        &[Val::String("Multiplayer".into())],
    );
    let body = attach(gui, ROOT, "", "Body", 6, 0., 0.);
    for (i, t) in TABS.iter().enumerate() {
        let path = format!("{ROOT}.Tab{i}");
        gui.invoke(&path, "SetText", &[Val::String(String::new())]);
        label(
            gui,
            &path,
            "Caption",
            101,
            10.,
            10.,
            175.,
            26.,
            17,
            if s.tab == i { PALE } else { GOLD },
            "CENTER",
            t,
        );
        if i == s.tab {
            rect(gui, &body, 50. + 196. * i as f64, 99., 178., 2., 0xfbdd91, 90.);
        }
    }
    for (id, text) in FOOTER.iter().zip([&s.action, &s.back]) {
        let path = format!("{ROOT}.{id}");
        show(gui, &path, !text.is_empty());
        if !text.is_empty() {
            gui.invoke(&path, "SetText", &[Val::String(text.clone())]);
        }
    }
    for i in 0..ROWS {
        let path = format!("{ROOT}.Row{i}");
        show(gui, &path, s.list && i < s.rows.len());
        if let Some((name, slot)) = s.rows.get(i) {
            let on = s.selected == Some(i);
            show(gui, &format!("{path}.Selected"), on);
            label(
                gui,
                &path,
                "Name",
                3,
                13.,
                12.,
                205.,
                30.,
                19,
                if on { PALE } else { GOLD },
                "LEFT",
                name,
            );
            label(gui, &path, "Slot", 4, 218., 13., 198., 30., 17, INK, "RIGHT", slot);
        }
    }
    for (i, t) in TOOLS.iter().enumerate() {
        let path = format!("{ROOT}.{t}");
        let visible = s.list
            && match i {
                0 => s.page > 0,
                1 => s.page + 1 < s.pages,
                _ => !s.busy,
            };
        show(gui, &path, visible);
        if visible {
            let text = if i == 2 && !s.filter.is_empty() { "Clear" } else { t };
            label(gui, &path, "Text", 4, 0., 5., 114., 27., 17, GOLD, "CENTER", text);
        }
    }
    if s.list {
        for (i, title) in [
            if s.tab == 0 { "Saved Games" } else { "Open Lobbies" },
            if s.tab == 0 { "Campaign" } else { "Lobby Details" },
        ]
        .into_iter()
        .enumerate()
        {
            let x = 70. + 454. * i as f64;
            let header = attach(
                gui,
                &body,
                "ParagonSubhead",
                &format!("Header{i}"),
                10 + i as i32,
                x,
                130.,
            );
            gui.set_variable(&format!("{header}._alpha"), Val::Number(44.));
            label(
                gui,
                &body,
                &format!("Heading{i}"),
                20 + i as i32,
                x,
                139.,
                437.,
                32.,
                21,
                GOLD,
                "CENTER",
                title,
            );
        }
        rect(gui, &body, 74., 181., 310., 36., 0x5b4830, 25.);
        rect(gui, &body, 74., 216., 310., 1., 0xc8ab69, 67.);
        let query = if s.filter.is_empty() {
            if s.tab == 0 {
                "Type to filter saves"
            } else {
                "Type a lobby name"
            }
        } else {
            &s.filter
        };
        label(
            gui,
            &body,
            "Query",
            31,
            82.,
            187.,
            292.,
            29.,
            17,
            if s.filter.is_empty() { INK } else { PALE },
            "LEFT",
            query,
        );
        label(
            gui, &body, "Empty", 32, 80., 340., 414., 105., 19, INK, "CENTER", &s.empty,
        );
        if s.pages > 0 {
            label(
                gui,
                &body,
                "Count",
                33,
                190.,
                587.,
                194.,
                27.,
                17,
                INK,
                "CENTER",
                &format!("Page {} of {}", s.page + 1, s.pages),
            );
        }
        rect(gui, &body, 516., 145., 1., 495., 0xc6a06a, 30.);
    }
    let (x, w, y) = if s.list { (547., 393., 213.) } else { (202., 620., 206.) };
    label(
        gui,
        &body,
        "Headline",
        40,
        x,
        y,
        w,
        70.,
        25,
        PALE,
        "CENTER",
        &s.headline,
    );
    label(
        gui,
        &body,
        "Detail",
        41,
        x,
        y + 78.,
        w,
        120.,
        19,
        INK,
        "CENTER",
        &s.detail,
    );
    rect(gui, &body, x + 28., y + 211., w - 56., 1., 0xd7b972, 48.);
    label(
        gui,
        &body,
        "Note",
        42,
        x,
        y + 245.,
        w,
        155.,
        18,
        GOLD,
        "CENTER",
        &s.note,
    );
    gui.invoke("_root", "paragonWirePanel", &[]);
}
