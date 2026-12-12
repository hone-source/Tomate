//! Registro en stderr, que recoge el núcleo. Las URLs se registran solo con [`origin`]: pueden
//! llevar tokens.

pub fn log(msg: impl AsRef<str>) {
    eprintln!("[tomate-browser-host] {}", msg.as_ref());
}

/// Esquema y anfitrión de una URL, sin ruta ni query.
pub fn origin(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            // Sin credenciales de usuario en el registro.
            let host = host.rsplit('@').next().unwrap_or(host);
            format!("{scheme}://{host}")
        }
        None => "(URL sin esquema)".into(),
    }
}
