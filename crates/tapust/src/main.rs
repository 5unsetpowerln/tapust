// tapust is a GUI program on Windows: started from the Start menu or the
// desktop, it opens no console window of its own.
#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tapust::run()
}
