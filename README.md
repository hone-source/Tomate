# Jito (Nombre en clave: Tomate)

Aplicación de transmisión en vivo para Linux escrita en Rust.

## Preparar el entorno

Requiere Flatpak con el remote Flathub. Se instala una sola vez (unos 3,5 GB de descarga):

```bash
flatpak install --system flathub org.flatpak.Builder org.gnome.Sdk//51 org.gnome.Platform//51 org.freedesktop.Sdk.Extension.rust-stable//26.08 org.freedesktop.Sdk.Extension.llvm23//26.08
```

La extensión `llvm23` solo se usa al compilar (libclang para el bindgen de pipewire-rs), pero `tools/sdk` la carga siempre: sin ella falla cualquier orden.

El `vacompositor` de GStreamer 1.28 no mezcla el alfa por píxel y las fuentes web se verían opacas. `tools/gst-va` compila el plugin `va` con el parche de `patches/gst-plugins-bad/` (descarga el tarball oficial y comprueba su sha256) y lo deja en `target/gst-plugins/`, que `tools/sdk` pone en `GST_PLUGIN_PATH`. Se ejecuta una vez y cada vez que cambie el GStreamer del SDK:

```bash
tools/gst-va
```

CEF 158.0.6 no está en el repositorio (`third_party/` lo ignora git). Se descarga solo en la primera compilación con `tools/sdk`, que pone `CEF_PATH` en `third_party/cef-158.0.6/cef_linux_x86_64`. Si en esa carpeta no está la versión 158.0.6, el build script del crate `cef` (`cef-dll-sys`) descarga la distribución mínima para Linux de `cef-builds.spotifycdn.com`, comprueba su sha1 con el índice de CEF y la extrae en `third_party/cef-158.0.6/cef_linux_x86_64/158.0.6/cef_linux_x86_64/`. Ocupa unos 1,9 GB extraída. No prepares la carpeta a mano: si `CEF_PATH` existe pero no tiene el `archive.json` que escribe el crate, este la descarta y descarga de nuevo.

```bash
tools/sdk cargo build -p tomate-browser-host
```

El manifiesto de Flatpak toma CEF de esa misma carpeta, así que hay que compilar así al menos una vez antes de construir el Flatpak.

## Trabajar

Todo se compila dentro del SDK, para que todos usen las mismas versiones de GStreamer y GTK:

```bash
tools/sdk cargo build --workspace   # compilar
tools/check                         # fmt y clippy, antes de cada commit
tools/sdk                           # shell dentro del SDK
```

Para el editor, `rust-toolchain.toml` fija el Rust del host a la misma versión que el SDK.

## Estructura del código

Los cinco crates de `crates/` y su papel están en la sección 11 de [docs/Arquitectura.md](docs/Arquitectura.md). Por dentro:

| Crate | Módulos |
| --- | --- |
| `protocol` | `engine`, `browser` y `preview` (mensajes de cada canal) y `wire` (tramas y `SCM_RIGHTS`) |
| `core` | `client` (frontera con la UI), `runtime` (el hilo del núcleo: órdenes, destinos, pantallas, procesos hijos e instantánea), `model` (documento del usuario, edición y persistencia), `spec` (spec del motor, regla 8 y derivación desde el documento), `processes` (supervisión del motor, del browser-host, enlace de medios y vista previa) y `services` (portal, almacén de secretos y cuenta de Twitch; la API de Twitch solo en `services/twitch/api.rs`) |
| `engine` | `reconcile` (spec → estado real, por tipo de objeto), `sources` (fuentes, su paso a `P`, fuentes web, archivos de vídeo, imágenes y audio por aplicación), `production` (pipeline `P`, reparto de paquetes, niveles de audio y vista previa), `destinations` (supervisor y pipeline de salida de cada destino), `scene`, `probe` y `ctx` |
| `browser-host` | `control` (canal con el núcleo: handshake y latidos), `engine_link` (enlace de medios con el motor), `outbox` (salida hacia el motor, sin bloquear a CEF), `ui_thread` (órdenes y pulso del hilo UI de CEF), `views` (vistas web), `handlers` (callbacks de CEF), `frames` (frames en memfd o DMA-BUF, con la conversión del alfa), `shm_pool` (pool de memfd de cada vista) y `audio` (paquetes de audio); `log` y `clock` |
| `ui-gtk` | Componentes de Relm4: `window` (raíz), `panels` (escenas, fuentes, mezclador, chat de Twitch con su ventana de autorización, `activation`, y las ventanas de añadir fuente, `add_source`, y de propiedades), `settings` (la ventana y un componente por página: lienzo, codificación con sus perfiles, destinos y cuenta de Twitch), `preview` (el componente, con `state` para la selección y el gesto, `geometry` para mover, redimensionar y ajustar sin GTK, y `draw` para el dibujo con cairo) y `toasts`; `core_link` (órdenes al núcleo y reparto de cada instantánea), `labels` (textos, iconos y CSS con que se presentan los datos del núcleo), `meter` (medidor de nivel), `widgets` y `style.css` (tema propio) |

Herramientas de desarrollo: `tomate-dev` (el motor sin la UI) con los specs y páginas de `dev/`, y `tools/rtmp-sink` como receptor RTMP local.

## Ejecutar la app

`tomate` (crate `ui-gtk`) es la app: la UI y el núcleo en el mismo proceso. El núcleo lanza el motor (`tomate-engine`) y, si hay fuentes web, el browser-host (`tomate-browser-host`, fuera de Flatpak con `--no-sandbox`); los busca junto a su propio ejecutable, o en `TOMATE_ENGINE` y `TOMATE_BROWSER_HOST`.

```bash
tools/sdk cargo build --workspace
tools/sdk target/debug/tomate
```

La configuración va en `$XDG_CONFIG_HOME/tomate/` (`settings.toml`, `collection.toml` y `profiles.toml`); `TOMATE_CONFIG_DIR` la cambia. Las stream keys no van ahí sino al almacén de secretos del sistema. Dentro del SDK el directorio personal es temporal, así que `tools/sdk` apunta las carpetas XDG a `target/sdk-home/`: allí quedan la configuración (`config/tomate/`), el llavero de oo7 (`data/keyrings/`) y la caché de GStreamer, separados de los del host. Ningún destino arranca solo al abrir la app.

Para probar sin Twitch, un receptor local y un destino con servidor `rtmp://127.0.0.1:19352/live` y stream key `key`:

```bash
tools/rtmp-sink 19352 /tmp/tomate-rx
```

Con la pista VOD (audio multipista de Enhanced RTMP), el ffmpeg 7.1 de Debian 13 no entiende la segunda pista y corta la conexión. El receptor tiene que ir dentro del SDK, que trae ffmpeg 8.1, y como allí solo se ve el repositorio, los archivos se guardan dentro de él:

```bash
tools/sdk tools/rtmp-sink 19352 target/tomate-rx
```

Lo que el motor aún no hace aparece desactivado o no aparece: audio del escritorio, transiciones, offset de sincronía y estadísticas. El mezclador muestra el nivel de cada fuente tras su fader y el de la mezcla que se transmite (tira «Salida»). El panel superior es la vista previa del programa que entrega el motor; mientras no llegan frames (motor arrancando o caído) muestra un esquema de la escena. En ella se seleccionan las fuentes con un clic (la misma selección que en la lista de fuentes), se mueven arrastrándolas por dentro y se redimensionan, con su proporción, con los tiradores de sus esquinas, que se quedan pegados al borde si la fuente se sale de la vista previa. Al moverlas o redimensionarlas se pegan a los bordes del lienzo y de las demás fuentes; con Ctrl pulsado van libres. A la derecha, el panel «Chat» muestra el chat de Twitch del canal de la cuenta con que se inicia sesión, que no se elige a mano; sin sesión no hay chat ni botón para verlo. Con ella, el botón «Chat» de la cabecera lo muestra u oculta. «Iniciar sesión con Twitch», en Ajustes › Cuenta de Twitch, abre una ventana de Twitch donde se entra con la cuenta y se autoriza a Jito: con ese único inicio de sesión se rellenan el canal del chat y la stream key del destino de Twitch, y el chat queda listo para escribir. La sesión se conserva entre arranques hasta «Cerrar sesión», en Ajustes › Cuenta de Twitch, que olvida la cuenta y el canal y borra lo que guardó el chat (la stream key se queda en el destino). Como alternativa, la ventana de Twitch ofrece autorizar en el navegador del sistema (conecta la cuenta, pero el chat queda sin sesión y no se muestra). Todo esto necesita el Client ID de la aplicación de Twitch (constante en `core/src/services/twitch/mod.rs` o `TOMATE_TWITCH_CLIENT_ID`).

En Ajustes › Destinos, un destino de Twitch puede llevar la «Pista VOD de Twitch», una segunda mezcla de audio que Twitch guarda en la VOD en lugar del audio del directo. Por defecto todo va al directo y a la VOD. En las Propiedades de una fuente con audio, la casilla «Pista VOD» la saca de la VOD: marcada en la música, se oye en el directo pero no queda en la VOD. Se puede cambiar en vivo.

## Probar el motor sin UI

`tomate-dev` lanza el motor a través del supervisor del núcleo y le envía un spec escrito en TOML (ejemplo en `dev/ejemplo.toml`, con receptores locales de `tools/rtmp-sink`). Las stream keys no van en el archivo: la del destino `a` se lee de `TOMATE_DEV_KEY_A`.

```bash
tools/sdk cargo build --release --workspace
tools/sdk env TOMATE_DEV_KEY_A=<key> target/release/tomate-dev dev/ejemplo.toml
```

Órdenes por la entrada estándar: `reload` (relee el archivo), `start <destino>`, `stop <destino>`, `reload-web <fuente>` y `quit`. Ningún destino arranca solo. Las fuentes de pantalla abren el diálogo del portal. `TOMATE_VIDEO_PATH=software` fuerza la ruta de CPU (`compositor` + `x264enc`).

Pista VOD: `dev/vod.toml` emite dos tonos, «musica» (440 Hz), que no va a la VOD, y «voz» (1000 Hz). El destino `local` lleva la pista VOD a un receptor en el puerto 19352 (dentro del SDK, ver arriba) y `sinvod` es el mismo destino sin ella, en el 19353. El destino `twitch` emite de verdad con la key de `TOMATE_DEV_KEY_TWITCH`, solo con `start twitch`.

Fuentes web: `dev/web.toml` pone la página de prueba de `dev/pages/` sobre unas barras. Una URL sin esquema es una ruta relativa al archivo; `TOMATE_DEV_URL_<ID>` la sustituye, para no escribir en el archivo el token de un widget real. `tomate-dev` lanza el browser-host cuando hay alguna fuente web (fuera de Flatpak con `--no-sandbox`) y el motor le declara las vistas. `TOMATE_WEB_CONSOLE=1` vuelca la consola de las páginas en el registro.

```bash
tools/sdk target/release/tomate-dev dev/web.toml
```

Dentro de Flatpak, con el sandbox de Chromium por zypak y el plugin parcheado del manifiesto (el renderizador no lee el directorio personal: las páginas de prueba se instalan en `/app/share/tomate-dev/` y se eligen con, por ejemplo, `--env=TOMATE_DEV_URL_WEB=file:///app/share/tomate-dev/test-page.html`):

```bash
flatpak run --filesystem=<directorio del spec> --command=tomate-dev io.github.hone_source.Tomate <spec.toml>
```

## Flatpak

`io.github.hone_source.Tomate.yml` es un manifiesto **de desarrollo**: la red está abierta al compilar, CEF sale de `third_party/` y no hay metainfo. Construye la app (orden por defecto), el motor, el browser-host con zypak, el plugin `va` parcheado y `tomate-dev`. Incluye una entrada de escritorio y un icono provisional (`data/`).

```bash
flatpak run org.flatpak.Builder --user --install --force-clean build-dir io.github.hone_source.Tomate.yml
flatpak run io.github.hone_source.Tomate
```

Dentro de Flatpak la configuración va a `~/.var/app/io.github.hone_source.Tomate/config/tomate/` y las stream keys al llavero cifrado de `~/.var/app/io.github.hone_source.Tomate/data/keyrings/`, por el portal Secret.
