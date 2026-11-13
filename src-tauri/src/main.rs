// En Windows, evita que se abra una consola detrás de la ventana en release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    hard_launcher_lib::run()
}
