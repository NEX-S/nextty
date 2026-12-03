fn main() -> std::io::Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .expect("run examples/tui_preview.py");
    nextty::tui::preview::run(std::path::Path::new(&root))
}
