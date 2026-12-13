// Desktop entry point; all real work lives in `lib.rs` so Android can reuse it.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    messeger_client_lib::run();
}
