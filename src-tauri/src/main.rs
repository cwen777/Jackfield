// Always use the Windows GUI subsystem so no console window opens in debug or release builds.
#![windows_subsystem = "windows"]

fn main() {
    relay_desktop::run();
}
