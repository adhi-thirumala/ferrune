//! Raster map tiles for shared places: which server they come from, and fetching them through a
//! bounded disk cache.
//!
//! Tiles come from the homeserver's own map (the `tile_server` of its client well-known) when
//! that is a raster map, else from OpenStreetMap under its tile usage policy: an identifying
//! User-Agent, attribution on the map, tiles kept for a week, and only tiles on screen asked for.
//! A request tells that server which place is looked at, so the UI asks for nothing until the
//! user has allowed maps.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime},
};

use ferrune_l10n::tr;
use matrix_sdk::{Client, reqwest};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::{OnceCell, Semaphore};
use tracing::warn;
use url::Url;

use crate::{
    Event, LocationUpdate,
    engine::Ctx,
    geo::TileId,
    html,
    vm::{Block, InlineStyle},
};

/// How long a cached tile is used without asking again; OpenStreetMap's policy asks for a week.
const FRESH: Duration = Duration::from_secs(7 * 24 * 3600);
/// The disk cache is pruned to three quarters of this once it grows past it.
const MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;
/// Written between two looks at the size of the whole cache.
const PRUNE_EVERY: u64 = MAX_CACHE_BYTES / 8;
const MAX_TILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_STYLE_BYTES: usize = 8 * 1024 * 1024;
/// Tiles downloading at once.
const CONCURRENT: usize = 4;
const TIMEOUT: Duration = Duration::from_secs(30);

/// Map requests, answered through [`LocationUpdate`].
#[derive(Debug)]
pub enum MapRequest {
    /// Find out where tiles come from; answered with [`LocationUpdate::Map`].
    Open,
    /// Answered with [`LocationUpdate::Tile`].
    Tile(TileId),
}

/// What drawing the map's tiles takes.
#[derive(Clone, Debug, PartialEq)]
pub struct MapSource {
    /// Points along a tile's side at its own zoom level.
    pub tile_size: u16,
    pub max_level: u8,
    /// Who made the map; must show on every map.
    pub attribution: Arc<str>,
    pub attribution_url: Option<Arc<str>>,
}

pub(crate) struct Maps {
    ctx: Arc<Ctx>,
    client: Client,
    tiles: Arc<Tiles>,
}

impl Maps {
    pub fn start(ctx: Arc<Ctx>, client: Client) -> Self {
        let agent = format!("{}/{} (+{})", ctx.config.client_name, env!("CARGO_PKG_VERSION"), ctx.config.client_uri);
        let tiles = Arc::new(Tiles::new(&agent, ctx.paths.tiles(), MAX_CACHE_BYTES));
        Self { ctx, client, tiles }
    }

    pub fn handle(&self, request: MapRequest) {
        let (ctx, client, tiles) = (self.ctx.clone(), self.client.clone(), self.tiles.clone());
        self.ctx.tasks().spawn(async move {
            let source = tiles.source(async || client.tile_server().await.map(|server| server.map_style_url)).await;
            let update = match request {
                MapRequest::Open => LocationUpdate::Map(source.map(Source::shown)),
                MapRequest::Tile(tile) => {
                    let image = match source {
                        Ok(source) => tiles.tile(source, tile).await,
                        Err(err) => Err(err),
                    };
                    LocationUpdate::Tile { tile, image }
                }
            };
            ctx.emit(Event::Location(update));
        });
    }

    /// Reports the map again, whose credit may be in our words.
    pub fn language_changed(&self) {
        if let Some(source) = self.tiles.source.get() {
            self.ctx.emit(Event::Location(LocationUpdate::Map(Ok(source.shown()))));
        }
    }
}

/// A tile server: a URL with `{z}`, `{x}` and `{y}` in it, and how to draw its tiles.
#[derive(Clone, Debug, PartialEq)]
struct Source {
    template: String,
    /// Rows count from the south, as TMS servers number them.
    south_up: bool,
    credit: Credit,
    /// The attribution in it is empty unless the server wrote it.
    map: MapSource,
}

/// Who wrote the attribution.
#[derive(Clone, Debug, PartialEq)]
enum Credit {
    Server,
    /// We name OpenStreetMap.
    OpenStreetMap,
    /// We name the server the tiles come from, if its address can be read.
    Host(Option<String>),
}

impl Source {
    /// The map with its attribution in the app's language, where the words are ours.
    fn shown(&self) -> MapSource {
        let attribution = match &self.credit {
            Credit::Server => self.map.attribution.clone(),
            Credit::OpenStreetMap => tr!("© OpenStreetMap contributors").into(),
            Credit::Host(Some(host)) => tr!("Map from {server}", server = host).into(),
            Credit::Host(None) => tr!("Map from your homeserver").into(),
        };
        MapSource { attribution, ..self.map.clone() }
    }

    fn openstreetmap() -> Self {
        Self {
            credit: Credit::OpenStreetMap,
            template: "https://tile.openstreetmap.org/{z}/{x}/{y}.png".into(),
            south_up: false,
            map: MapSource {
                tile_size: 256,
                max_level: 19,
                attribution: "".into(),
                attribution_url: Some("https://www.openstreetmap.org/copyright".into()),
            },
        }
    }

    fn url(&self, tile: TileId) -> String {
        let y = if self.south_up { (1u32 << tile.z) - 1 - tile.y } else { tile.y };
        self.template
            .replace("{z}", &tile.z.to_string())
            .replace("{x}", &tile.x.to_string())
            .replace("{y}", &y.to_string())
            .replace("{ratio}", "")
    }

    /// This source's part of the cache: another server's tiles never stand in for its own.
    fn folder(&self) -> String {
        let digest = Sha256::new().chain_update([u8::from(self.south_up)]).chain_update(&self.template).finalize();
        hex::encode(&digest[..8])
    }
}

/// A Mapbox style, as far as it tells whether the map is one layer of raster tiles.
#[derive(Deserialize)]
struct Style {
    sources: BTreeMap<String, StyleSource>,
    layers: Vec<StyleLayer>,
}

#[derive(Deserialize)]
struct StyleLayer {
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
}

/// A style's source, or the TileJSON document it points at.
#[derive(Default, Deserialize)]
#[serde(default)]
struct StyleSource {
    #[serde(rename = "type")]
    kind: String,
    url: Option<String>,
    tiles: Vec<String>,
    #[serde(rename = "tileSize")]
    tile_size: Option<f64>,
    maxzoom: Option<f64>,
    attribution: Option<String>,
    scheme: Option<String>,
}

impl Style {
    /// The raster source drawing the whole map; `None` when anything on it is drawn from vectors.
    fn raster(mut self) -> Option<StyleSource> {
        let mut layers = self.layers.iter().filter(|layer| layer.kind != "background").peekable();
        let base = layers.peek()?.source.clone()?;
        let raster = layers.all(|layer| {
            layer.kind == "raster" && layer.source.as_ref().and_then(|id| self.sources.get(id)).is_some_and(|s| s.kind == "raster")
        });
        raster.then(|| self.sources.remove(&base)).flatten()
    }
}

impl StyleSource {
    /// `None` when the server doesn't address its tiles by zoom, column and row.
    fn into_source(self, base: &Url) -> Option<Source> {
        let template = self.tiles.into_iter().find(|url| ["{z}", "{x}", "{y}"].iter().all(|part| url.contains(part)))?;
        // Joining would escape the braces of a template that is already whole.
        let template = if template.contains("://") {
            template
        } else {
            base.join(&template).ok()?.as_str().replace("%7B", "{").replace("%7D", "}")
        };
        let (credit, attribution, attribution_url) = credit(self.attribution.as_deref(), &template);
        Some(Source {
            south_up: self.scheme.as_deref() == Some("tms"),
            credit,
            map: MapSource {
                // The style specification's default is 512.
                tile_size: self.tile_size.unwrap_or(512.0).clamp(64.0, 1024.0) as u16,
                max_level: self.maxzoom.unwrap_or(22.0).clamp(0.0, 22.0) as u8,
                attribution,
                attribution_url,
            },
            template,
        })
    }
}

/// The text and first link of an attribution written in HTML, or else whom to name.
fn credit(attribution: Option<&str>, template: &str) -> (Credit, Arc<str>, Option<Arc<str>>) {
    if let Some(attribution) = attribution {
        let rich = html::to_rich(attribution);
        let text = rich.plain();
        if !text.is_empty() {
            let link = rich.blocks.iter().find_map(|block| match block {
                Block::Paragraph(inline) => inline.spans.iter().find_map(|span| match &span.style {
                    InlineStyle::Link(url) => Some(url.clone()),
                    _ => None,
                }),
                _ => None,
            });
            return (Credit::Server, text.into(), link);
        }
    }
    let host = Url::parse(template).ok().and_then(|url| url.host_str().map(str::to_owned));
    (Credit::Host(host), "".into(), None)
}

struct Tiles {
    http: Result<reqwest::Client, String>,
    folder: PathBuf,
    source: OnceCell<Source>,
    slots: Semaphore,
    max_bytes: u64,
    /// Bytes written since the cache was last pruned; starts high so the first tile checks what
    /// earlier runs left.
    written: AtomicU64,
}

impl Tiles {
    fn new(agent: &str, folder: PathBuf, max_bytes: u64) -> Self {
        let http = reqwest::Client::builder().user_agent(agent).timeout(TIMEOUT).build().map_err(|err| err.to_string());
        Self {
            http,
            folder,
            source: OnceCell::new(),
            slots: Semaphore::new(CONCURRENT),
            max_bytes,
            written: AtomicU64::new(PRUNE_EVERY),
        }
    }

    /// Where this session's tiles come from, given the homeserver's map style URL. A homeserver
    /// with a map of its own that can't be reached is an error, tried again next time: falling
    /// back would show a stranger the places it meant to keep to itself.
    async fn source(&self, style_url: impl AsyncFnOnce() -> Option<String>) -> Result<&Source, String> {
        self.source
            .get_or_try_init(|| async {
                match style_url().await {
                    Some(url) => Ok(self.resolve(&url).await?.unwrap_or_else(Source::openstreetmap)),
                    None => Ok(Source::openstreetmap()),
                }
            })
            .await
    }

    /// The raster tiles behind a map style URL; `None` when the map isn't made of any.
    async fn resolve(&self, style_url: &str) -> Result<Option<Source>, String> {
        let base = Url::parse(style_url).map_err(|err| err.to_string())?;
        // Some servers advertise the tiles themselves instead of a style.
        let direct = StyleSource { tiles: vec![style_url.to_owned()], tile_size: Some(256.0), ..Default::default() };
        if let Some(source) = direct.into_source(&base) {
            return Ok(Some(source));
        }
        let style = self.get(style_url, MAX_STYLE_BYTES).await?;
        let Some(mut source) = serde_json::from_slice::<Style>(&style).ok().and_then(Style::raster) else {
            return Ok(None);
        };
        if let (true, Some(url)) = (source.tiles.is_empty(), &source.url) {
            let base = base.join(url).map_err(|err| err.to_string())?;
            let document = self.get(base.as_str(), MAX_STYLE_BYTES).await?;
            let described: StyleSource = serde_json::from_slice(&document).map_err(|err| err.to_string())?;
            source = StyleSource {
                tile_size: source.tile_size,
                maxzoom: source.maxzoom.or(described.maxzoom),
                attribution: source.attribution.or(described.attribution),
                scheme: described.scheme.or(source.scheme),
                ..described
            };
            return Ok(source.into_source(&base));
        }
        Ok(source.into_source(&base))
    }

    /// A tile's image: from the cache while fresh, else from the server, else the stale copy.
    async fn tile(&self, source: &Source, tile: TileId) -> Result<Arc<[u8]>, String> {
        let path = self.folder.join(source.folder()).join(format!("{}-{}-{}", tile.z, tile.x, tile.y));
        let cached = read_cached(&path).await;
        if let Some((image, true)) = cached {
            return Ok(image);
        }
        let fetched = {
            let _slot = self.slots.acquire().await.map_err(|err| err.to_string())?;
            self.get(&source.url(tile), MAX_TILE_BYTES).await
        };
        match (fetched, cached) {
            (Ok(image), _) => {
                self.keep(&path, &image).await;
                Ok(image.into())
            }
            (Err(_), Some((image, _))) => Ok(image),
            (Err(err), None) => Err(err),
        }
    }

    async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, String> {
        let http = self.http.as_ref().map_err(Clone::clone)?;
        // Errors leave out the URL, which names the place looked at and may hold an API key.
        let fail = |err: reqwest::Error| err.without_url().to_string();
        let mut response = http.get(url).send().await.and_then(reqwest::Response::error_for_status).map_err(fail)?;
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(fail)? {
            if body.len() + chunk.len() > limit {
                return Err(tr!("the map server's answer is too large").into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// Writes a tile to the cache. Failing only costs downloading it again.
    async fn keep(&self, path: &Path, image: &[u8]) {
        let part = path.with_extension("part");
        let write = async {
            tokio::fs::create_dir_all(path.parent().expect("tiles live in their source's folder")).await?;
            tokio::fs::write(&part, image).await?;
            tokio::fs::rename(&part, path).await
        };
        if let Err(err) = write.await {
            return warn!("couldn't cache a map tile: {err}");
        }
        let written = self.written.fetch_add(image.len() as u64, Ordering::Relaxed) + image.len() as u64;
        if written >= PRUNE_EVERY.min(self.max_bytes / 8) {
            self.written.store(0, Ordering::Relaxed);
            let (folder, max_bytes) = (self.folder.clone(), self.max_bytes);
            if let Ok(Err(err)) = tokio::task::spawn_blocking(move || prune(&folder, max_bytes)).await {
                warn!("couldn't prune the map tile cache: {err}");
            }
        }
    }
}

/// A cached tile and whether it is recent enough to use without asking the server.
async fn read_cached(path: &Path) -> Option<(Arc<[u8]>, bool)> {
    let image = tokio::fs::read(path).await.ok()?;
    let fetched = tokio::fs::metadata(path).await.and_then(|meta| meta.modified()).ok()?;
    let fresh = SystemTime::now().duration_since(fetched).is_ok_and(|age| age < FRESH);
    Some((image.into(), fresh))
}

/// Deletes the tiles fetched longest ago once all of them take more than `max_bytes`.
fn prune(folder: &Path, max_bytes: u64) -> std::io::Result<()> {
    let mut files = Vec::new();
    for source in std::fs::read_dir(folder)? {
        for file in std::fs::read_dir(source?.path())? {
            let file = file?;
            let meta = file.metadata()?;
            files.push((meta.modified()?, meta.len(), file.path()));
        }
    }
    let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
    if total <= max_bytes {
        return Ok(());
    }
    files.sort_unstable();
    for (_, len, path) in files {
        if total <= max_bytes / 4 * 3 {
            break;
        }
        std::fs::remove_file(path)?;
        total -= len;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        sync::Mutex,
    };

    use super::*;

    #[test]
    fn flipping_the_same_tile_template_uses_a_different_cache() {
        let mut source = Source::openstreetmap();
        let xyz = source.folder();
        source.south_up = true;
        assert_ne!(source.folder(), xyz);
    }

    /// A tile server on this machine: answers from `routes`, 404 for the rest, and remembers
    /// every request's path and User-Agent.
    struct Server {
        url: String,
        seen: Arc<Mutex<Vec<(String, String)>>>,
        most_at_once: Arc<AtomicU64>,
    }

    impl Server {
        fn start(routes: impl Fn(&str, &str) -> Option<Vec<u8>> + Send + Sync + 'static) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("a local port");
            let url = format!("http://{}", listener.local_addr().expect("bound"));
            let (seen, most_at_once) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU64::new(0)));
            let (log, most, base, routes) = (seen.clone(), most_at_once.clone(), url.clone(), Arc::new(routes));
            std::thread::spawn(move || {
                let open = Arc::new(AtomicU64::new(0));
                for stream in listener.incoming() {
                    let (log, most, open, base, routes) =
                        (log.clone(), most.clone(), open.clone(), base.clone(), routes.clone());
                    std::thread::spawn(move || {
                        let mut stream = stream.expect("a connection");
                        let mut lines = BufReader::new(stream.try_clone().expect("clone")).lines().map_while(Result::ok);
                        let Some(path) = lines.next().and_then(|line| line.split(' ').nth(1).map(str::to_owned)) else { return };
                        let agent = lines
                            .take_while(|line| !line.is_empty())
                            .filter_map(|line| line.split_once(": ").map(|(k, v)| (k.to_ascii_lowercase(), v.to_owned())))
                            .find(|(name, _)| name == "user-agent")
                            .map(|(_, agent)| agent)
                            .unwrap_or_default();
                        most.fetch_max(open.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        log.lock().unwrap().push((path.clone(), agent));
                        std::thread::sleep(Duration::from_millis(20));
                        let (status, body) = match routes(&base, &path) {
                            Some(body) => ("200 OK", body),
                            None => ("404 Not Found", Vec::new()),
                        };
                        open.fetch_sub(1, Ordering::SeqCst);
                        write!(stream, "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()).ok();
                        stream.write_all(&body).ok();
                    });
                }
            });
            Self { url, seen, most_at_once }
        }

        fn paths(&self) -> Vec<String> {
            self.seen.lock().unwrap().iter().map(|(path, _)| path.clone()).collect()
        }
    }

    fn tiles(folder: &Path, max_bytes: u64) -> Tiles {
        crate::init_tls();
        Tiles::new("Ferrune/test (+https://ferrune.invalid)", folder.to_owned(), max_bytes)
    }

    async fn source<'a>(tiles: &'a Tiles, url: &str) -> Result<&'a Source, String> {
        tiles.source(async || Some(url.to_owned())).await
    }

    fn age(folder: &Path, by: Duration) {
        for source in std::fs::read_dir(folder).unwrap() {
            for file in std::fs::read_dir(source.unwrap().path()).unwrap() {
                let file = std::fs::File::options().write(true).open(file.unwrap().path()).unwrap();
                file.set_modified(SystemTime::now() - by).unwrap();
            }
        }
    }

    const TILE: TileId = TileId { z: 3, x: 4, y: 2 };

    #[tokio::test]
    async fn a_raster_style_names_the_tiles_and_their_makers() {
        let server = Server::start(|base, path| match path {
            "/style.json" => Some(
                format!(
                    r##"{{"version":8,"sources":{{"osm":{{"type":"raster","url":"{base}/tiles.json","tileSize":256}},"labels":{{"type":"vector","url":"x"}}}},
                    "layers":[{{"id":"bg","type":"background"}},{{"id":"map","type":"raster","source":"osm"}}]}}"##
                )
                .into_bytes(),
            ),
            "/tiles.json" => Some(
                br#"{"tilejson":"2.2.0","tiles":["/t/{z}/{x}/{y}.png"],"maxzoom":14,"scheme":"tms",
                "attribution":"<a href=\"https://example.org/about\">&copy; Example Maps</a>"}"#
                    .to_vec(),
            ),
            "/t/3/4/5.png" => Some(b"tile".to_vec()),
            _ => None,
        });
        let dir = tempfile::tempdir().unwrap();
        let tiles = tiles(dir.path(), MAX_CACHE_BYTES);
        let source = source(&tiles, &format!("{}/style.json", server.url)).await.unwrap();
        assert_eq!(
            source.map,
            MapSource {
                tile_size: 256,
                max_level: 14,
                attribution: "© Example Maps".into(),
                attribution_url: Some("https://example.org/about".into()),
            }
        );
        // Rows of a TMS server count from the south.
        assert_eq!(&*tiles.tile(source, TILE).await.unwrap(), b"tile");
        assert!(server.seen.lock().unwrap().iter().all(|(_, agent)| agent == "Ferrune/test (+https://ferrune.invalid)"));
    }

    #[tokio::test]
    async fn vector_maps_fall_back_to_openstreetmap_but_unreachable_ones_do_not() {
        let server = Server::start(|_, path| {
            (path == "/vector.json").then(|| {
                br#"{"sources":{"v":{"type":"vector","url":"x"},"hills":{"type":"raster","tiles":["https://x/{z}/{x}/{y}"]}},
                "layers":[{"type":"raster","source":"hills"},{"type":"line","source":"v"}]}"#
                    .to_vec()
            })
        });
        let dir = tempfile::tempdir().unwrap();
        let vector = tiles(dir.path(), MAX_CACHE_BYTES);
        assert_eq!(source(&vector, &format!("{}/vector.json", server.url)).await, Ok(&Source::openstreetmap()));
        let unreachable = tiles(dir.path(), MAX_CACHE_BYTES);
        assert!(source(&unreachable, &format!("{}/gone.json", server.url)).await.is_err());
        assert_eq!(unreachable.source(async || None).await, Ok(&Source::openstreetmap()));
    }

    #[tokio::test]
    async fn tiles_are_downloaded_once_a_week_and_outlive_the_server() {
        let up = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let answers = up.clone();
        let server = Server::start(move |_, _| answers.load(Ordering::SeqCst).then(|| b"tile".to_vec()));
        let dir = tempfile::tempdir().unwrap();
        let first = tiles(dir.path(), MAX_CACHE_BYTES);
        let template = format!("{}/{{z}}/{{x}}/{{y}}.png", server.url);
        let origin = source(&first, &template).await.unwrap().clone();
        assert_eq!(&*first.tile(&origin, TILE).await.unwrap(), b"tile");
        // Another run of the app finds it on disk.
        let second = tiles(dir.path(), MAX_CACHE_BYTES);
        second.tile(&origin, TILE).await.unwrap();
        assert_eq!(server.paths(), ["/3/4/2.png"]);
        age(dir.path(), FRESH + Duration::from_secs(1));
        second.tile(&origin, TILE).await.unwrap();
        assert_eq!(server.paths().len(), 2, "a week-old tile is fetched again");
        age(dir.path(), FRESH + Duration::from_secs(1));
        up.store(false, Ordering::SeqCst);
        assert_eq!(&*second.tile(&origin, TILE).await.unwrap(), b"tile", "an old tile beats none");
        let missing = second.tile(&origin, TileId { x: 5, ..TILE }).await.unwrap_err();
        assert!(!missing.contains("/3/5/2"), "errors don't name the place: {missing}");
    }

    #[tokio::test]
    async fn few_tiles_download_at_once_and_the_cache_stays_small() {
        let server = Server::start(|_, _| Some(vec![7; 1000]));
        let dir = tempfile::tempdir().unwrap();
        let tiles = tiles(dir.path(), 10_000);
        let template = format!("{}/{{z}}/{{x}}/{{y}}.png", server.url);
        let origin = source(&tiles, &template).await.unwrap();
        let all = (0..40).map(|x| tiles.tile(origin, TileId { z: 6, x, y: 1 }));
        assert!(futures_util::future::join_all(all).await.iter().all(Result::is_ok));
        assert!(server.most_at_once.load(Ordering::SeqCst) <= CONCURRENT as u64);
        let kept: u64 = std::fs::read_dir(dir.path().join(origin.folder())).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
        assert!((1..=12_000).contains(&kept), "{kept} bytes kept");
    }
}
