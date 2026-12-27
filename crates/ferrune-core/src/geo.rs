//! Places on Earth: `geo:` URIs, coordinates and map links as people paste them, and the Web
//! Mercator projection of raster map tiles. Pure maths, shared by the engine and the UI.

use url::Url;

/// How far north and south Web Mercator's square world reaches, in degrees.
pub const MAX_LATITUDE: f64 = 85.051_128_779_806_59;
pub const MIN_ZOOM: f64 = 1.0;
pub const MAX_ZOOM: f64 = 19.0;
/// Points across the whole world at zoom 0, as every slippy map counts zoom levels.
const WORLD: f64 = 256.0;

/// A position in WGS 84 degrees: latitude within ±90, longitude in −180 (exclusive) to 180.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    latitude: f64,
    longitude: f64,
    /// The radius the position is known to, in metres.
    accuracy: Option<f64>,
}

impl Place {
    /// `None` when the coordinates name no point on Earth.
    pub fn new(latitude: f64, longitude: f64) -> Option<Self> {
        if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
            return None;
        }
        // RFC 5870: every meridian meets at the poles, and −180° is 180°.
        let longitude = if latitude.abs() == 90.0 {
            0.0
        } else if longitude == -180.0 {
            180.0
        } else {
            longitude
        };
        Some(Self { latitude, longitude, accuracy: None })
    }

    /// The same place, known to within `metres`; ignored unless it is a distance.
    pub fn with_accuracy(mut self, metres: f64) -> Self {
        self.accuracy = (metres.is_finite() && metres >= 0.0).then_some(metres);
        self
    }

    pub fn latitude(&self) -> f64 {
        self.latitude
    }

    pub fn longitude(&self) -> f64 {
        self.longitude
    }

    pub fn accuracy(&self) -> Option<f64> {
        self.accuracy
    }

    /// Reads an RFC 5870 `geo:` URI. Altitude and unknown parameters are dropped; coordinates in
    /// another reference system than WGS 84 are not understood.
    pub fn from_uri(uri: &str) -> Option<Self> {
        let (scheme, rest) = uri.trim().split_once(':')?;
        if !scheme.eq_ignore_ascii_case("geo") {
            return None;
        }
        // Android writes places it has a name for as `geo:0,0?q=lat,lon(name)`.
        let (rest, query) = rest.split_once('?').map_or((rest, None), |(path, query)| (path, Some(query)));
        let mut parts = rest.split(';');
        let mut coordinates = parts.next()?.split(',').map(|n| n.parse::<f64>().ok());
        let (latitude, longitude) = (coordinates.next()??, coordinates.next()??);
        match (coordinates.next(), coordinates.next()) {
            (None | Some(Some(_)), None) => {}
            _ => return None,
        }
        let mut place = Self::new(latitude, longitude)?;
        for parameter in parts {
            let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
            if name.eq_ignore_ascii_case("crs") && !value.eq_ignore_ascii_case("wgs84") {
                return None;
            }
            if name.eq_ignore_ascii_case("u") {
                place = place.with_accuracy(value.parse().unwrap_or(f64::NAN));
            }
        }
        if let Some(query) = query.filter(|_| place.latitude == 0.0 && place.longitude == 0.0) {
            let named = url::form_urlencoded::parse(query.as_bytes()).find(|(name, _)| name == "q");
            return named.map_or(Some(place), |(_, q)| pair(q.split('(').next().unwrap_or_default()));
        }
        Some(place)
    }

    /// The RFC 5870 URI of this place, to a tenth of a metre.
    pub fn uri(&self) -> String {
        let mut uri = format!("geo:{},{}", rounded(self.latitude), rounded(self.longitude));
        if let Some(accuracy) = self.accuracy {
            uri.push_str(&format!(";u={}", accuracy.round()));
        }
        uri
    }

    /// "51.500800, -0.124700", as people paste coordinates between maps.
    pub fn coordinates(&self) -> String {
        format!("{:.6}, {:.6}", self.latitude, self.longitude)
    }

    /// This place on openstreetmap.org, the page Element links to.
    pub fn browser_url(&self) -> String {
        let (latitude, longitude) = (rounded(self.latitude), rounded(self.longitude));
        format!("https://www.openstreetmap.org/?mlat={latitude}&mlon={longitude}#map=16/{latitude}/{longitude}")
    }

    /// Reads what someone pastes to name a place: a `geo:` URI, a link to OpenStreetMap, Google
    /// Maps or another map with the coordinates in it, or decimal or degree-minute-second
    /// coordinates. Never goes online, so shortened links that hide the coordinates give `None`.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim();
        match input.split_once(':') {
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("geo") => Self::from_uri(input),
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
                from_link(&Url::parse(input).ok()?)
            }
            _ => pair(input),
        }
    }

    /// This place on the Web Mercator square: `[0, 0]` is the north-west corner, `[1, 1]` the
    /// south-east. The poles land on the edges.
    pub fn world(&self) -> [f64; 2] {
        let latitude = self.latitude.clamp(-MAX_LATITUDE, MAX_LATITUDE).to_radians();
        let y = 0.5 - latitude.sin().atanh() / std::f64::consts::TAU;
        [self.longitude / 360.0 + 0.5, y.clamp(0.0, 1.0)]
    }

    /// The place at a point of the Web Mercator square, which repeats east and west.
    pub fn from_world([x, y]: [f64; 2]) -> Self {
        let latitude = ((0.5 - y.clamp(0.0, 1.0)) * std::f64::consts::TAU).sinh().atan().to_degrees();
        let longitude = (x.rem_euclid(1.0) - 0.5) * 360.0;
        Self::new(latitude, longitude).expect("the projection's range is on Earth")
    }
}

/// Six decimals of a degree are 0.1 m; more would only pretend to be precise.
fn rounded(degrees: f64) -> f64 {
    // Adding zero turns −0 into 0.
    (degrees * 1e6).round() / 1e6 + 0.0
}

/// The coordinates in a map link, preferring the marked place over where the map is looking.
fn from_link(url: &Url) -> Option<Place> {
    let query = |name: &str| url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value);
    let both = |latitude: &str, longitude: &str| {
        Place::new(query(latitude)?.trim().parse().ok()?, query(longitude)?.trim().parse().ok()?)
    };
    let path = percent_decoded(url.path());
    both("mlat", "mlon")
        .or_else(|| google_place(&path))
        .or_else(|| {
            ["q", "query", "ll", "destination", "daddr", "coordinate", "marker", "center"]
                .into_iter()
                .find_map(|name| pair(query(name)?.trim_start_matches("loc:")))
        })
        .or_else(|| path.split('/').find_map(|part| viewport(part.strip_prefix('@')?)))
        .or_else(|| short_link(url))
        .or_else(|| path.split('/').find_map(pair))
        .or_else(|| both("lat", "lon"))
        .or_else(|| {
            let map = url.fragment()?.split('&').find_map(|part| part.strip_prefix("map="))?;
            let mut parts = map.split('/').skip(1);
            Place::new(parts.next()?.parse().ok()?, parts.next()?.parse().ok()?)
        })
}

fn percent_decoded(path: &str) -> String {
    // The form decoder also turns '+' into a space, which separates coordinates just as well.
    url::form_urlencoded::parse(path.replace(['=', '&'], " ").as_bytes()).map(|(name, _)| name.into_owned()).collect()
}

/// The place a Google Maps link is about: `…!3d<latitude>!4d<longitude>…`.
fn google_place(path: &str) -> Option<Place> {
    let (_, rest) = path.rsplit_once("!3d")?;
    let (latitude, rest) = rest.split_once("!4d")?;
    Place::new(latitude.parse().ok()?, rest.split(['!', '/']).next()?.parse().ok()?)
}

/// `latitude,longitude,17z`: where a Google Maps link is looking.
fn viewport(part: &str) -> Option<Place> {
    let mut numbers = part.split(',');
    Place::new(numbers.next()?.parse().ok()?, numbers.next()?.parse().ok()?)
}

/// OpenStreetMap's short links (`osm.org/go/0EEQjE--`) interleave the bits of both coordinates in
/// a base 64 of their own.
fn short_link(url: &Url) -> Option<Place> {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_~";
    if !matches!(url.host_str()?.trim_start_matches("www."), "osm.org" | "openstreetmap.org") {
        return None;
    }
    let code = url.path().strip_prefix("/go/")?;
    let (mut x, mut y, mut bits) = (0u64, 0u64, 0);
    for byte in code.bytes().take_while(|byte| !matches!(byte, b'-' | b'=')) {
        let digit = DIGITS.iter().position(|&d| d == if byte == b'@' { b'~' } else { byte })?;
        for pair in [digit >> 4, digit >> 2, digit] {
            x = x << 1 | (pair as u64 >> 1 & 1);
            y = y << 1 | (pair as u64 & 1);
        }
        bits += 3;
        if bits > 48 {
            return None;
        }
    }
    let size = (1u64 << bits) as f64;
    (bits > 0).then(|| Place::new(y as f64 / size * 180.0 - 90.0, x as f64 / size * 360.0 - 180.0)).flatten()
}

/// Two bare coordinates, latitude first: `51.5, -0.12`, `51.5° N, 0.12° W` or
/// `51°30′3″N 0°7′12″W`. Letters may put the longitude first.
fn pair(input: &str) -> Option<Place> {
    let is_number = |c: char| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | '−');
    let mut angles: Vec<(f64, Option<char>)> = Vec::with_capacity(2);
    // The degrees, minutes and seconds read since the last hemisphere letter.
    let mut parts: Vec<f64> = Vec::with_capacity(3);
    let lettered = input.contains(['N', 'S', 'n', 's']) && input.contains(['E', 'W', 'e', 'w']);
    let mut rest = input.trim();
    while let Some(c) = rest.chars().next() {
        if is_number(c) {
            let end = rest.find(|c| !is_number(c)).unwrap_or(rest.len());
            let number = rest[..end].replace('−', "-").parse::<f64>().ok()?;
            rest = &rest[end..];
            if lettered {
                parts.push(number);
            } else {
                angles.push((number, None));
            }
            continue;
        }
        rest = &rest[c.len_utf8()..];
        match c.to_ascii_uppercase() {
            letter @ ('N' | 'S' | 'E' | 'W') if lettered => {
                let mut scale = 1.0;
                let mut angle = 0.0;
                if parts.is_empty() || parts.len() > 3 || parts.iter().any(|&part| part < 0.0) {
                    return None;
                }
                for part in parts.drain(..) {
                    angle += part / scale;
                    scale *= 60.0;
                }
                angles.push((if matches!(letter, 'S' | 'W') { -angle } else { angle }, Some(letter)));
            }
            ',' | ';' | '°' | 'º' | '\'' | '"' | '′' | '″' | '’' | '”' => {}
            c if c.is_whitespace() => {}
            _ => return None,
        }
    }
    if !parts.is_empty() {
        return None;
    }
    match angles[..] {
        [(longitude, Some('E' | 'W')), (latitude, Some('N' | 'S'))] => Place::new(latitude, longitude),
        [(latitude, None | Some('N' | 'S')), (longitude, None | Some('E' | 'W'))] => Place::new(latitude, longitude),
        _ => None,
    }
}

/// One raster tile: column `x` and row `y` of the `2^z` by `2^z` grid over the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileId {
    pub z: u8,
    pub x: u32,
    pub y: u32,
}

/// Where a tile draws on a map: `x` and `y` points right of and below the map's centre, `size`
/// points a side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedTile {
    pub tile: TileId,
    pub x: f64,
    pub y: f64,
    pub size: f64,
}

/// What a map looks at. Zoom is continuous; tiles of the nearest level are scaled to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// The map's centre on the Web Mercator square.
    centre: [f64; 2],
    zoom: f64,
}

impl Camera {
    pub fn new(centre: Place, zoom: f64) -> Self {
        Self { centre: centre.world(), zoom: zoom.clamp(MIN_ZOOM, MAX_ZOOM) }
    }

    /// Most of the inhabited world, for a map with no place to show yet.
    pub fn world() -> Self {
        Self { centre: [0.5, 0.4], zoom: MIN_ZOOM }
    }

    pub fn centre(&self) -> Place {
        Place::from_world(self.centre)
    }

    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// Points across the whole world at this zoom.
    fn scale(&self) -> f64 {
        WORLD * self.zoom.exp2()
    }

    /// Moves the map's content by this many points, as dragging it does.
    pub fn pan(&mut self, dx: f64, dy: f64) {
        let scale = self.scale();
        self.centre = [(self.centre[0] - dx / scale).rem_euclid(1.0), (self.centre[1] - dy / scale).clamp(0.0, 1.0)];
    }

    /// Zooms by `levels`, keeping what is `x`, `y` points from the centre under the pointer.
    pub fn zoom_about(&mut self, levels: f64, x: f64, y: f64) {
        self.pan(-x, -y);
        self.zoom = (self.zoom + levels).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan(x, y);
    }

    /// Where `place` draws, in points right of and below the centre: the nearest of its copies on
    /// a map that repeats across the antimeridian.
    pub fn offset(&self, place: Place) -> [f64; 2] {
        let [x, y] = place.world();
        let dx = (x - self.centre[0] + 0.5).rem_euclid(1.0) - 0.5;
        [dx * self.scale(), (y - self.centre[1]) * self.scale()]
    }

    /// The tiles covering a map of `width` by `height` points, from a server whose tiles are
    /// `tile_size` points a side and stop at `max_level`.
    pub fn tiles(&self, width: f64, height: f64, tile_size: f64, max_level: u8) -> impl Iterator<Item = PlacedTile> + use<> {
        let scale = self.scale();
        let level = (scale / tile_size).log2().round().clamp(0.0, f64::from(max_level)) as u8;
        let count = 1i64 << level;
        let size = scale / count as f64;
        let (left, top) = (self.centre[0] * scale, self.centre[1] * scale);
        let span = |middle: f64, length: f64| {
            ((middle - length / 2.0) / size).floor() as i64..((middle + length / 2.0) / size).ceil() as i64
        };
        let (columns, rows) = (span(left, width), span(top, height));
        (rows.start.max(0)..rows.end.min(count)).flat_map(move |row| {
            columns.clone().map(move |column| PlacedTile {
                tile: TileId { z: level, x: column.rem_euclid(count) as u32, y: row as u32 },
                x: column as f64 * size - left,
                y: row as f64 * size - top,
                size,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(latitude: f64, longitude: f64) -> Place {
        Place::new(latitude, longitude).expect("valid coordinates")
    }

    fn near(a: Place, b: Place) -> bool {
        (a.latitude - b.latitude).abs() < 1e-6 && (a.longitude - b.longitude).abs() < 1e-6
    }

    #[test]
    fn geo_uris() {
        assert_eq!(Place::from_uri("geo:51.5008,-0.1247"), Some(at(51.5008, -0.1247)));
        assert_eq!(Place::from_uri("GEO:51.5008,-0.1247,30;U=35"), Some(at(51.5008, -0.1247).with_accuracy(35.0)));
        assert_eq!(Place::from_uri("geo:1,2;crs=WGS84;u=5.5;foo=bar;flag"), Some(at(1.0, 2.0).with_accuracy(5.5)));
        assert_eq!(Place::from_uri("geo:0,0?q=48.8584,2.2945(Eiffel+Tower)"), Some(at(48.8584, 2.2945)));
        // A nonsensical uncertainty doesn't make the place unknown.
        assert_eq!(Place::from_uri("geo:1,2;u=-3").and_then(|p| p.accuracy()), None);
        for bad in [
            "", "geo:", "geo:1", "geo:1,", "geo:a,b", "geo:91,0", "geo:0,181", "geo:nan,0", "geo:inf,0", "geo:1,2,3,4",
            "geo:1,2,x", "geo:1,2;crs=moon-2011", "https://example.org/1,2", "1,2",
        ] {
            assert_eq!(Place::from_uri(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_poles_and_the_antimeridian_have_one_name() {
        assert_eq!(at(90.0, 120.0), at(90.0, 0.0));
        assert_eq!(at(10.0, -180.0), at(10.0, 180.0));
    }

    #[test]
    fn uris_round_trip_without_false_precision() {
        let place = at(51.500812345678, -0.124712345678).with_accuracy(12.4);
        assert_eq!(place.uri(), "geo:51.500812,-0.124712;u=12");
        assert_eq!(Place::from_uri(&at(-33.8568, 151.2153).uri()), Some(at(-33.8568, 151.2153)));
        assert_eq!(at(-0.00000001, 0.0).uri(), "geo:0,0");
    }

    #[test]
    fn pasted_coordinates() {
        let london = at(51.5008, -0.1247);
        for text in ["51.5008, -0.1247", " 51.5008 -0.1247 ", "51.5008,-0.1247", "51.5008; −0.1247", "51.5008° N, 0.1247° W", "0.1247W 51.5008N"] {
            assert_eq!(Place::parse(text), Some(london), "{text:?}");
        }
        let sydney = Place::parse("33°51′24.5″S 151°12′55.1″E").expect("degrees, minutes and seconds");
        assert!(near(sydney, at(-(33.0 + 51.0 / 60.0 + 24.5 / 3600.0), 151.0 + 12.0 / 60.0 + 55.1 / 3600.0)));
        for bad in ["", "London", "51.5", "1 2 3", "51.5N", "51.5N 12", "91, 0", "N E", "1.2.3, 4", "51.5N 0.1N", "somewhere 1, 2"] {
            assert_eq!(Place::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn map_links() {
        let paris = at(48.8584, 2.2945);
        for link in [
            "geo:48.8584,2.2945",
            "https://www.openstreetmap.org/?mlat=48.8584&mlon=2.2945#map=5/10/20",
            "https://www.openstreetmap.org/#map=17/48.8584/2.2945",
            "https://www.openstreetmap.org/node/123#map=17/48.8584/2.2945&layers=N",
            "https://www.google.com/maps/@48.8584,2.2945,17z",
            "https://www.google.com/maps/place/Eiffel+Tower/@48.1,2.1,17z/data=!3m1!4b1!4m6!3m5!1s0x47e6:0x8d!8m2!3d48.8584!4d2.2945!16zL20",
            "https://www.google.co.uk/maps?q=48.8584,2.2945",
            "https://maps.google.com/?q=loc:48.8584,2.2945",
            "https://www.google.com/maps/search/?api=1&query=48.8584%2C2.2945",
            "https://www.google.com/maps/search/48.8584,+2.2945",
            "https://maps.apple.com/?ll=48.8584,2.2945&q=Eiffel%20Tower",
        ] {
            assert_eq!(Place::parse(link), Some(paris), "{link}");
        }
        assert_eq!(Place::parse("https://osm.org/go/0N0W"), Some(at(55.810546875, 14.150390625)));
        // What openstreetmap.org itself redirects this short link to.
        let short = Place::parse("https://osm.org/go/0EEQjE--").expect("an OpenStreetMap short link");
        assert!(near(short, at(51.510_772_705_078, 0.054_931_640_625)));
        for bad in ["https://maps.app.goo.gl/abcDEF", "https://example.org/", "https://osm.org/go/", "matrix:r/a:b", "https://www.openstreetmap.org/?mlat=99&mlon=2"] {
            assert_eq!(Place::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn mercator_round_trips() {
        for place in [at(0.0, 0.0), at(51.5008, -0.1247), at(-33.8568, 151.2153), at(84.9, -179.9), at(-85.0, 179.999)] {
            assert!(near(Place::from_world(place.world()), place), "{place:?}");
        }
        assert_eq!(at(0.0, 0.0).world(), [0.5, 0.5]);
        // The projection cuts the poles off at its square's edges.
        assert!(at(90.0, 0.0).world()[1].abs() < 1e-9);
        assert!((at(-90.0, 0.0).world()[1] - 1.0).abs() < 1e-9);
        assert!((Place::from_world([0.5, 0.0]).latitude() - MAX_LATITUDE).abs() < 1e-9);
        assert_eq!(Place::from_world([1.25, 0.5]), at(0.0, -90.0));
    }

    #[test]
    fn tiles_follow_the_usual_numbering() {
        // The OpenStreetMap wiki's example: Tokyo's tile at zoom 18.
        let camera = Camera::new(at(35.6590699, 139.7006793), 18.0);
        let tiles: Vec<_> = camera.tiles(1.0, 1.0, 256.0, 19).collect();
        assert!(tiles.iter().any(|t| t.tile == TileId { z: 18, x: 232_798, y: 103_246 }), "{tiles:?}");
        // Bigger tiles come from one level lower, and a server's last level is stretched.
        assert!(camera.tiles(1.0, 1.0, 512.0, 19).all(|t| t.tile.z == 17 && t.size == 512.0));
        assert!(camera.tiles(1.0, 1.0, 256.0, 16).all(|t| t.tile.z == 16 && t.size == 1024.0));
    }

    #[test]
    fn tiles_cover_the_map_across_the_antimeridian_and_stop_at_the_poles() {
        let camera = Camera::new(at(0.0, 180.0), 4.0);
        let tiles: Vec<_> = camera.tiles(600.0, 300.0, 256.0, 19).collect();
        assert!(tiles.iter().any(|t| t.tile.x == 0) && tiles.iter().any(|t| t.tile.x == 15), "{tiles:?}");
        for (x, y) in [(-300.0, -150.0), (299.0, 149.0), (0.0, 0.0)] {
            assert!(tiles.iter().any(|t| (t.x..t.x + t.size).contains(&x) && (t.y..t.y + t.size).contains(&y)), "{x},{y}");
        }
        let north = Camera::new(at(90.0, 0.0), 3.0);
        assert!(north.tiles(400.0, 400.0, 256.0, 19).all(|t| t.tile.y < 8 && t.y >= 0.0));
    }

    #[test]
    fn places_draw_at_their_nearest_copy() {
        let camera = Camera::new(at(0.0, 179.0), 4.0);
        let [x, _] = camera.offset(at(0.0, -179.0));
        assert!((x - 2.0 / 360.0 * 256.0 * 16.0).abs() < 1e-6, "{x}");
    }

    #[test]
    fn panning_and_zooming_keep_the_pointer_on_its_place() {
        let mut camera = Camera::new(at(51.5, -0.12), 10.0);
        camera.pan(30.0, -20.0);
        let [x, y] = camera.offset(at(51.5, -0.12));
        assert!((x - 30.0).abs() < 1e-6 && (y + 20.0).abs() < 1e-6);
        camera.zoom_about(1.5, 30.0, -20.0);
        let [x, y] = camera.offset(at(51.5, -0.12));
        assert!((x - 30.0).abs() < 1e-6 && (y + 20.0).abs() < 1e-6 && camera.zoom() == 11.5);
        camera.zoom_about(100.0, 0.0, 0.0);
        assert_eq!(camera.zoom(), MAX_ZOOM);
        // Panning past the pole stops there; past the antimeridian it goes round.
        camera.pan(0.0, 1e12);
        assert!((camera.centre().latitude() - MAX_LATITUDE).abs() < 1e-9);
        let mut camera = Camera::new(at(0.0, 179.0), 5.0);
        camera.pan(-(2.0 / 360.0 * 256.0 * 32.0), 0.0);
        assert!((camera.centre().longitude() + 179.0).abs() < 1e-9);
    }
}
