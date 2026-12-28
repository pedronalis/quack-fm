//! Best-effort desktop notifications via `org.freedesktop.Notifications`.
//! Always dispatches on a short-lived background thread so the UI never blocks.

use std::collections::HashMap;
use zbus::zvariant::Value;

pub fn send(title: &str, body: &str) {
    let title = title.to_string();
    let body = body.to_string();
    let _ = std::thread::Builder::new().name("qk-notify".into()).spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let Ok(proxy) = zbus::blocking::Proxy::new(
            &conn,
            "org.freedesktop.Notifications",
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
        ) else {
            return;
        };
        let actions: Vec<&str> = Vec::new();
        let hints: HashMap<&str, Value<'_>> = HashMap::new();
        let _: Result<u32, _> = proxy.call(
            "Notify",
            &("Quack", 0u32, "quack", title.as_str(), body.as_str(), actions, hints, 5000i32),
        );
    });
}
