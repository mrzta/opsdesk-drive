//! Draws each screen to a picture when `OPS_DESK_SHOTS` names a folder, to look at while
//! designing. Always checks that they can be shown.

use super::*;
use slint::platform::{
    software_renderer::{MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType, SoftwareRenderer},
    Platform, WindowAdapter,
};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

const WIDTH: u32 = 390;
const HEIGHT: u32 = 780;

fn draw(window: &MinimalSoftwareWindow, name: &str) {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let mut pixels = vec![PremultipliedRgbaColor::default(); (WIDTH * HEIGHT) as usize];
    window.draw_if_needed(|renderer: &SoftwareRenderer| {
        renderer.render(&mut pixels, WIDTH as usize);
    });
    let first = pixels[0];
    let plain = pixels.iter().all(|p| (p.red, p.green, p.blue) == (first.red, first.green, first.blue));
    assert!(!plain, "{name} is empty");
    if let Some(dir) = std::env::var_os("OPS_DESK_SHOTS") {
        let mut file = format!("P6 {WIDTH} {HEIGHT} 255\n").into_bytes();
        file.extend(pixels.iter().flat_map(|p| [p.red, p.green, p.blue]));
        std::fs::write(std::path::PathBuf::from(dir).join(format!("{name}.ppm")), file).unwrap();
    }
}

#[test]
fn every_screen_can_be_shown() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Offscreen(window.clone()))).unwrap();
    let app = App::new().unwrap();
    window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
    app.show().unwrap();
    app.set_server(DEFAULT_SERVER.into());
    app.set_version("v0.1.14".into());
    draw(&window, "start");

    let mut c = Controller::new(&app, Default::default(), Default::default(), Default::default());
    c.state.restoring = false;
    c.render(&app);
    app.set_email("me@example.com".into());
    app.set_password("password".into());
    draw(&window, "sign-in");
    app.set_form(Form::Create);
    c.state.status = "The two passwords are not the same.".into();
    c.render(&app);
    draw(&window, "create");

    c.state.status.clear();
    c.state.signed_in = true;
    let node = |id: &str, name: &str, is_dir: bool, size_bytes: u64| drive_ffi::NodeSummary {
        name: name.into(),
        size_bytes,
        ..navigation::tests::node(id, None, is_dir)
    };
    c.render(&app);
    draw(&window, "empty");
    c.state.listed(
        vec![
            node("1", "Photos", true, 0),
            node("2", "Work", true, 0),
            node("3", "Holiday plans with a rather long name that has to be cut.docx", false, 48_200),
            node("4", "Invoice.pdf", false, 1_240_000),
        ],
        None,
    );
    c.render(&app);
    draw(&window, "files");
    let preview = app.global::<PreviewState>();
    preview.set_showing(true);
    preview.set_title("Notes.txt".into());
    preview.set_kind("text".into());
    preview.set_body("A small text preview.\nSecond line.".into());
    preview.set_has_file(true);
    draw(&window, "preview");
    preview.set_showing(false);
    c.state.select("4");
    c.render(&app);
    draw(&window, "menu");
    app.set_ask_text("Invoice.pdf".into());
    app.set_ask(Ask::Rename);
    draw(&window, "rename");
    app.set_ask(Ask::Nothing);
    c.state.selected = None;
    c.state.recovery_key = "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6789".into();
    c.render(&app);
    draw(&window, "recovery-key");
    c.state.recovery_key.clear();
    c.state.show(Screen::Settings);
    c.render(&app);
    draw(&window, "settings");
}
