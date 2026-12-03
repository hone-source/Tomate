//! Spike 3: almacén de secretos con oo7, fuera y dentro de Flatpak. No es parte de la app.
//!
//! Uso:
//! - `tomate-secret-spike cycle`: guarda, busca, lee, compara y borra una key de prueba, con
//!   tiempos.
//! - `tomate-secret-spike put <ref>` / `get <ref>` / `del <ref>`: para comprobar que la key
//!   sobrevive entre ejecuciones. `put` guarda un valor de prueba fijo; `get` solo dice si coincide
//!   (nunca imprime el valor).

use std::collections::HashMap;
use std::process::ExitCode;
use std::time::Instant;

use oo7::Keyring;

const ATTR: &str = "tomate-key-ref";
const TEST_VALUE: &str = "live_spike_0123456789abcdef";

fn attrs(r: &str) -> HashMap<&str, &str> {
    HashMap::from([(ATTR, r)])
}

fn backend(k: &Keyring) -> &'static str {
    match k {
        Keyring::File(..) => "archivo cifrado (portal Secret)",
        Keyring::DBus(_) => "Secret Service (D-Bus)",
    }
}

async fn open() -> Result<Keyring, String> {
    let t = Instant::now();
    let k = Keyring::new().await.map_err(|e| format!("abrir: {e}"))?;
    println!(
        "sandbox: {}; backend: {}; abrir: {:.1} ms",
        ashpd::is_sandboxed(),
        backend(&k),
        ms(t)
    );
    Ok(k)
}

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

async fn put(k: &Keyring, r: &str) -> Result<(), String> {
    let t = Instant::now();
    k.create_item("Tomate: stream key de prueba", &attrs(r), TEST_VALUE, true)
        .await
        .map_err(|e| format!("guardar: {e}"))?;
    println!("guardar: {:.1} ms", ms(t));
    Ok(())
}

/// Devuelve si existe y, si existe, si el valor coincide.
async fn get(k: &Keyring, r: &str) -> Result<Option<bool>, String> {
    let t = Instant::now();
    let items = k
        .search_items(&attrs(r))
        .await
        .map_err(|e| format!("buscar: {e}"))?;
    println!("buscar: {:.1} ms, {} ítems", ms(t), items.len());
    let Some(item) = items.first() else {
        return Ok(None);
    };
    let t = Instant::now();
    let secret = item.secret().await.map_err(|e| format!("leer: {e}"))?;
    println!("leer: {:.1} ms", ms(t));
    Ok(Some(secret.as_bytes() == TEST_VALUE.as_bytes()))
}

async fn del(k: &Keyring, r: &str) -> Result<(), String> {
    let t = Instant::now();
    k.delete(&attrs(r))
        .await
        .map_err(|e| format!("borrar: {e}"))?;
    println!("borrar: {:.1} ms", ms(t));
    Ok(())
}

async fn run(args: &[String]) -> Result<(), String> {
    let k = open().await?;
    match args {
        [c] if c == "cycle" => {
            let r = format!("spike-{}", std::process::id());
            put(&k, &r).await?;
            println!("coincide: {:?}", get(&k, &r).await?);
            del(&k, &r).await?;
            println!("tras borrar: {:?}", get(&k, &r).await?);
        }
        [c, r] if c == "put" => put(&k, r).await?,
        [c, r] if c == "get" => println!("coincide: {:?}", get(&k, r).await?),
        [c, r] if c == "del" => del(&k, r).await?,
        _ => {
            return Err(
                "uso: tomate-secret-spike cycle | put <ref> | get <ref> | del <ref>".into(),
            );
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match oo7::zbus::block_on(run(&args)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
