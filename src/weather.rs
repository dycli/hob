//! Weather from Open-Meteo (no key required) plus optional U.S. NOAA/NWS
//! station observations, NEXRAD radar metadata, and active alerts:
//! - Current conditions (with apparent temperature / real feel, pressure,
//!   visibility, cloud cover, wind & gusts)
//! - MinuteCast (next 3 hours in 15-minute intervals)
//! - Hourly (next 72 hours)
//! - Daily + far-out outlook (next 16 days)
//! - Exact forecast model grid point and nearest physical NOAA/ASOS stations &
//!   Doppler radar site with distances from home.

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use ureq::Agent;

use crate::core::{Cached, Fault, Health};

/// Refresh cadence for forecast, MinuteCast, alerts, and live station obs.
const FRESH: Duration = Duration::from_secs(600);
/// Station locations and radar metadata change rarely; refresh daily.
const STATIC_FRESH: Duration = Duration::from_secs(86_400);
/// Cap negative caching of static metadata so transient NWS failures recover quickly.
const STATIC_NEG_FRESH: Duration = Duration::from_secs(300);

const DAYS: u32 = 16;
const HOURS: u32 = 72;
const MINUTELY_STEPS: u32 = 12; // 12 * 15m = 3 hours
const MAX_STATIONS: usize = 6;
const LIVE_OBS_STATIONS: usize = 3;

const NWS_UA: &str = "hob/0.1 (home weather client)";

pub struct Weather {
    lat: f64,
    lon: f64,
    zone: String,
    url: String,
    agent: Agent,
    nws_agent: Agent,
    held: Cached<Report>,
    nws_static: Mutex<Option<(Instant, Option<NwsStatic>)>>,
}

/// Complete weather payload served at `GET /api/v1/weather`.
/// All original fields (`now`, `hours`, `days`) stay backwards-compatible for
/// wall frames and MCP cards while exposing MinuteCast, 16-day, and station data.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Report {
    pub now: Now,
    pub hours: Vec<Hour>,
    pub days: Vec<Day>,
    pub minutely: Vec<MinutePoint>,
    pub location: Location,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stations: Option<StationsInfo>,
    pub alerts: Vec<Alert>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Location {
    pub lat: f64,
    pub lon: f64,
    pub zone: String,
    pub grid_lat: f64,
    pub grid_lon: f64,
    pub grid_distance_mi: f64,
    pub elevation_ft: f64,
    pub model: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Now {
    pub temp: f64,
    pub feels: f64,
    pub code: u8,
    pub day: bool,
    pub humidity: f64,
    pub dew: f64,
    pub wind: f64,
    pub gust: f64,
    /// Degrees the wind blows from.
    pub from: f64,
    pub uv: f64,
    pub pressure_inhg: Option<f64>,
    pub cloud_cover: Option<f64>,
    pub visibility_mi: Option<f64>,
    pub precip_in: f64,
    pub observed_at: String,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct MinutePoint {
    pub time: String,
    /// Inches during this 15-minute step.
    pub precip_in: f64,
    pub rain_in: f64,
    pub snow_in: f64,
    pub temp: f64,
    pub feels: f64,
    pub code: u8,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Hour {
    pub time: String,
    pub temp: f64,
    pub feels: f64,
    pub code: u8,
    pub day: bool,
    pub rain: Option<u8>,
    pub precip_in: f64,
    pub snow_in: f64,
    pub wind: f64,
    pub gust: f64,
    pub wind_from: f64,
    pub humidity: f64,
    pub dew: f64,
    pub uv: f64,
    pub clouds: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Day {
    pub date: String,
    pub code: u8,
    pub high: f64,
    pub low: f64,
    pub feels_high: f64,
    pub feels_low: f64,
    pub rain: Option<u8>,
    /// Liquid equivalent inches expected.
    pub fall: f64,
    pub snow_in: f64,
    pub precip_hours: f64,
    pub wind_max: f64,
    pub gust_max: f64,
    pub sunrise: String,
    pub sunset: String,
    pub uv: Option<f64>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct StationsInfo {
    pub city: Option<String>,
    pub state: Option<String>,
    pub office: Option<String>,
    pub grid: Option<String>,
    pub radar: Option<RadarSite>,
    pub nearest: Vec<StationReading>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct RadarSite {
    pub id: String,
    pub name: String,
    pub station_type: String,
    pub lat: f64,
    pub lon: f64,
    pub distance_mi: f64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct StationReading {
    pub id: String,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub elevation_ft: Option<f64>,
    pub distance_mi: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_f: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feels_f: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dew_f: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub humidity: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_mph: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gust_mph: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wind_from: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pressure_inhg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visibility_mi: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Alert {
    pub event: String,
    pub severity: String,
    pub headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ends: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<String>,
}

// ---- Open-Meteo raw response types ----

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    latitude: f64,
    #[serde(default)]
    longitude: f64,
    #[serde(default)]
    elevation: f64,
    current: Current,
    #[serde(default)]
    minutely_15: Option<Minutely15>,
    hourly: Hourly,
    daily: Daily,
}

#[derive(Deserialize)]
struct Current {
    #[serde(default)]
    time: String,
    temperature_2m: f64,
    apparent_temperature: f64,
    weather_code: u8,
    is_day: u8,
    relative_humidity_2m: f64,
    dew_point_2m: f64,
    wind_speed_10m: f64,
    wind_gusts_10m: f64,
    wind_direction_10m: f64,
    uv_index: f64,
    #[serde(default)]
    surface_pressure: Option<f64>,
    #[serde(default)]
    cloud_cover: Option<f64>,
    #[serde(default)]
    visibility: Option<f64>,
    #[serde(default)]
    precipitation: Option<f64>,
}

#[derive(Deserialize, Default)]
struct Minutely15 {
    #[serde(default)]
    time: Vec<String>,
    #[serde(default)]
    precipitation: Vec<Option<f64>>,
    #[serde(default)]
    rain: Vec<Option<f64>>,
    #[serde(default)]
    snowfall: Vec<Option<f64>>,
    #[serde(default)]
    temperature_2m: Vec<Option<f64>>,
    #[serde(default)]
    apparent_temperature: Vec<Option<f64>>,
    #[serde(default)]
    weather_code: Vec<Option<u8>>,
}

#[derive(Deserialize)]
struct Hourly {
    time: Vec<String>,
    temperature_2m: Vec<f64>,
    #[serde(default)]
    apparent_temperature: Vec<Option<f64>>,
    weather_code: Vec<u8>,
    is_day: Vec<u8>,
    precipitation_probability: Vec<Option<u8>>,
    #[serde(default)]
    precipitation: Vec<Option<f64>>,
    #[serde(default)]
    snowfall: Vec<Option<f64>>,
    #[serde(default)]
    wind_speed_10m: Vec<Option<f64>>,
    #[serde(default)]
    wind_gusts_10m: Vec<Option<f64>>,
    #[serde(default)]
    wind_direction_10m: Vec<Option<f64>>,
    #[serde(default)]
    relative_humidity_2m: Vec<Option<f64>>,
    #[serde(default)]
    dew_point_2m: Vec<Option<f64>>,
    #[serde(default)]
    uv_index: Vec<Option<f64>>,
    #[serde(default)]
    cloud_cover: Vec<Option<f64>>,
}

#[derive(Deserialize)]
struct Daily {
    time: Vec<String>,
    weather_code: Vec<u8>,
    temperature_2m_max: Vec<f64>,
    temperature_2m_min: Vec<f64>,
    #[serde(default)]
    apparent_temperature_max: Vec<Option<f64>>,
    #[serde(default)]
    apparent_temperature_min: Vec<Option<f64>>,
    precipitation_probability_max: Vec<Option<u8>>,
    precipitation_sum: Vec<Option<f64>>,
    #[serde(default)]
    snowfall_sum: Vec<Option<f64>>,
    #[serde(default)]
    precipitation_hours: Vec<Option<f64>>,
    #[serde(default)]
    wind_speed_10m_max: Vec<Option<f64>>,
    #[serde(default)]
    wind_gusts_10m_max: Vec<Option<f64>>,
    sunrise: Vec<String>,
    sunset: Vec<String>,
    uv_index_max: Vec<Option<f64>>,
}

// ---- NWS cached metadata & raw response types ----

#[derive(Clone)]
struct NwsStatic {
    city: Option<String>,
    state: Option<String>,
    office: Option<String>,
    grid: Option<String>,
    radar: Option<RadarSite>,
    stations: Vec<StationMeta>,
}

#[derive(Clone)]
struct StationMeta {
    id: String,
    name: String,
    lat: f64,
    lon: f64,
    elevation_ft: Option<f64>,
    distance_mi: f64,
}

#[derive(Deserialize)]
struct NwsPointResp {
    properties: NwsPointProps,
}

#[derive(Deserialize)]
struct NwsPointProps {
    cwa: Option<String>,
    #[serde(rename = "gridX")]
    grid_x: Option<i64>,
    #[serde(rename = "gridY")]
    grid_y: Option<i64>,
    #[serde(rename = "radarStation")]
    radar_station: Option<String>,
    #[serde(rename = "observationStations")]
    observation_stations: Option<String>,
    #[serde(rename = "relativeLocation")]
    relative_location: Option<NwsRelLoc>,
}

#[derive(Deserialize)]
struct NwsRelLoc {
    properties: NwsRelLocProps,
}

#[derive(Deserialize)]
struct NwsRelLocProps {
    city: Option<String>,
    state: Option<String>,
}

#[derive(Deserialize)]
struct NwsStationsResp {
    features: Vec<NwsStationFeature>,
}

#[derive(Deserialize)]
struct NwsStationFeature {
    geometry: Option<GeoPoint>,
    properties: NwsStationProps,
}

#[derive(Deserialize)]
struct NwsStationProps {
    #[serde(rename = "stationIdentifier")]
    station_identifier: String,
    name: String,
    elevation: Option<NwsMeasure>,
}

#[derive(Deserialize)]
struct NwsRadarResp {
    geometry: Option<GeoPoint>,
    properties: NwsRadarProps,
}

#[derive(Deserialize)]
struct NwsRadarProps {
    id: Option<String>,
    name: Option<String>,
    #[serde(rename = "stationType")]
    station_type: Option<String>,
}

#[derive(Deserialize)]
struct GeoPoint {
    coordinates: Vec<f64>,
}

#[derive(Deserialize)]
struct NwsObsListResp {
    features: Vec<NwsObsFeature>,
}

#[derive(Deserialize)]
struct NwsObsFeature {
    properties: NwsObsProps,
}

#[derive(Deserialize)]
struct NwsObsProps {
    timestamp: Option<String>,
    #[serde(rename = "textDescription")]
    text_description: Option<String>,
    temperature: Option<NwsMeasure>,
    dewpoint: Option<NwsMeasure>,
    #[serde(rename = "windChill")]
    wind_chill: Option<NwsMeasure>,
    #[serde(rename = "heatIndex")]
    heat_index: Option<NwsMeasure>,
    #[serde(rename = "relativeHumidity")]
    relative_humidity: Option<NwsMeasure>,
    #[serde(rename = "windSpeed")]
    wind_speed: Option<NwsMeasure>,
    #[serde(rename = "windGust")]
    wind_gust: Option<NwsMeasure>,
    #[serde(rename = "windDirection")]
    wind_direction: Option<NwsMeasure>,
    #[serde(rename = "barometricPressure")]
    barometric_pressure: Option<NwsMeasure>,
    #[serde(rename = "seaLevelPressure")]
    sea_level_pressure: Option<NwsMeasure>,
    visibility: Option<NwsMeasure>,
}

#[derive(Deserialize)]
struct NwsMeasure {
    #[serde(rename = "unitCode")]
    unit_code: Option<String>,
    value: Option<f64>,
}

#[derive(Deserialize)]
struct NwsAlertsResp {
    features: Vec<NwsAlertFeature>,
}

#[derive(Deserialize)]
struct NwsAlertFeature {
    properties: NwsAlertProps,
}

#[derive(Deserialize)]
struct NwsAlertProps {
    event: Option<String>,
    severity: Option<String>,
    headline: Option<String>,
    ends: Option<String>,
    #[serde(rename = "areaDesc")]
    area_desc: Option<String>,
}

impl Weather {
    /// For a place given as `latitude,longitude`, days in zone `zone`.
    pub fn new(place: &str, zone: &str) -> Result<Self, String> {
        let (lat, lon) = place
            .split_once(',')
            .and_then(|(a, b)| Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?)))
            .ok_or("HOB_WEATHER is latitude,longitude")?;
        let url = format!(
            "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}\
             &current=temperature_2m,apparent_temperature,weather_code,is_day,relative_humidity_2m,\
             dew_point_2m,wind_speed_10m,wind_gusts_10m,wind_direction_10m,uv_index,\
             surface_pressure,cloud_cover,visibility,precipitation\
             &minutely_15=precipitation,rain,snowfall,weather_code,temperature_2m,apparent_temperature\
             &hourly=temperature_2m,apparent_temperature,weather_code,is_day,precipitation_probability,\
             precipitation,snowfall,wind_speed_10m,wind_gusts_10m,wind_direction_10m,\
             relative_humidity_2m,dew_point_2m,uv_index,cloud_cover\
             &daily=weather_code,temperature_2m_max,temperature_2m_min,\
             apparent_temperature_max,apparent_temperature_min,precipitation_probability_max,\
             precipitation_sum,snowfall_sum,precipitation_hours,wind_speed_10m_max,wind_gusts_10m_max,\
             sunrise,sunset,uv_index_max\
             &temperature_unit=fahrenheit&wind_speed_unit=mph&precipitation_unit=inch\
             &timezone={zone}&forecast_days={DAYS}&forecast_hours={HOURS}&forecast_minutely_15={MINUTELY_STEPS}"
        );
        let agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(25)))
            .build()
            .into();
        let nws_agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();
        Ok(Weather {
            lat,
            lon,
            zone: zone.to_owned(),
            url,
            agent,
            nws_agent,
            held: Cached::new(FRESH),
            nws_static: Mutex::new(None),
        })
    }

    /// The forecast as last fetched within FRESH.
    pub fn report(&self) -> Result<Report, Fault> {
        self.held.get(|| self.fetch())
    }

    /// Stale-while-revalidate forecast for HTTP callers.
    pub fn report_swr(self: &std::sync::Arc<Self>) -> Result<std::sync::Arc<Report>, Fault> {
        let me = std::sync::Arc::clone(self);
        self.held.get_swr(
            || self.fetch(),
            move || {
                std::thread::spawn(move || me.held.finish_refresh(|| me.fetch()));
            },
        )
    }

    pub fn health(&self) -> Health {
        self.held.tracker.health("weather")
    }

    fn fetch(&self) -> Result<Report, String> {
        let answer: Answer = self
            .agent
            .get(&self.url)
            .call()
            .and_then(|mut r| r.body_mut().read_json())
            .map_err(|e| format!("weather: {e}"))?;

        let mut report = read(answer, self.lat, self.lon, &self.zone);

        // Best-effort U.S. NOAA/NWS enrichment: nearest ASOS/AWOS stations,
        // live station readings, NEXRAD radar site, and active weather alerts.
        // Alerts run independently of static metadata so a transient metadata
        // error cannot suppress severe weather alerts.
        let (stations, alerts) = std::thread::scope(|s| {
            let alerts_handle = s.spawn(|| self.fetch_alerts());
            let stations = self.load_nws_static().map(|meta| {
                let live_count = meta.stations.len().min(LIVE_OBS_STATIONS);
                let mut nearest: Vec<StationReading> = std::thread::scope(|st_scope| {
                    let live_handles: Vec<_> = meta.stations[..live_count]
                        .iter()
                        .map(|st| st_scope.spawn(move || self.enrich_station(st)))
                        .collect();
                    live_handles
                        .into_iter()
                        .enumerate()
                        .map(|(i, h)| {
                            h.join()
                                .unwrap_or_else(|_| StationReading::from_meta(&meta.stations[i]))
                        })
                        .collect()
                });
                nearest.extend(
                    meta.stations[live_count..]
                        .iter()
                        .map(StationReading::from_meta),
                );
                StationsInfo {
                    city: meta.city,
                    state: meta.state,
                    office: meta.office,
                    grid: meta.grid,
                    radar: meta.radar,
                    nearest,
                }
            });
            let alerts = alerts_handle.join().unwrap_or_default();
            (stations, alerts)
        });
        report.stations = stations;
        report.alerts = alerts;

        Ok(report)
    }

    fn load_nws_static(&self) -> Option<NwsStatic> {
        if let Ok(guard) = self.nws_static.lock()
            && let Some((at, ref val)) = *guard
        {
            let ttl = if val.is_some() {
                STATIC_FRESH
            } else {
                STATIC_NEG_FRESH
            };
            if at.elapsed() < ttl {
                return val.clone();
            }
        }

        let fetched = self.fetch_nws_static();
        if let Ok(mut guard) = self.nws_static.lock() {
            *guard = Some((Instant::now(), fetched.clone()));
        }
        fetched
    }

    fn nws_get<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Option<T> {
        self.nws_agent
            .get(url)
            .header("User-Agent", NWS_UA)
            .header("Accept", "application/geo+json")
            .call()
            .ok()
            .and_then(|mut r| r.body_mut().read_json().ok())
    }

    fn fetch_nws_static(&self) -> Option<NwsStatic> {
        let pt_url = format!(
            "https://api.weather.gov/points/{:.4},{:.4}",
            self.lat, self.lon
        );
        let pt: NwsPointResp = self.nws_get(&pt_url)?;
        let p = pt.properties;

        let city = p
            .relative_location
            .as_ref()
            .and_then(|r| r.properties.city.clone());
        let state = p
            .relative_location
            .as_ref()
            .and_then(|r| r.properties.state.clone());
        let office = p.cwa.clone();
        let grid = match (p.grid_x, p.grid_y) {
            (Some(x), Some(y)) => Some(format!("{x},{y}")),
            _ => None,
        };

        let radar = p.radar_station.as_deref().and_then(|rid| {
            let r_url = format!("https://api.weather.gov/radar/stations/{rid}");
            let resp: NwsRadarResp = self.nws_get(&r_url)?;
            let coords = resp.geometry?.coordinates;
            if coords.len() < 2 {
                return None;
            }
            let (rlon, rlat) = (coords[0], coords[1]);
            Some(RadarSite {
                id: resp.properties.id.unwrap_or_else(|| rid.to_owned()),
                name: resp.properties.name.unwrap_or_else(|| rid.to_owned()),
                station_type: resp
                    .properties
                    .station_type
                    .unwrap_or_else(|| "WSR-88D".to_owned()),
                lat: rlat,
                lon: rlon,
                distance_mi: round1(haversine_mi(self.lat, self.lon, rlat, rlon)),
            })
        });

        let mut stations = Vec::new();
        if let Some(st_url) = p.observation_stations {
            let url = format!("{st_url}?limit={MAX_STATIONS}");
            if let Some(resp) = self.nws_get::<NwsStationsResp>(&url) {
                for f in resp.features.into_iter().take(MAX_STATIONS) {
                    let Some(coords) = f.geometry.map(|g| g.coordinates) else {
                        continue;
                    };
                    if coords.len() < 2 {
                        continue;
                    }
                    let (slon, slat) = (coords[0], coords[1]);
                    let elev_ft = f
                        .properties
                        .elevation
                        .and_then(|m| m.value)
                        .map(|m| (m * 3.28084).round());
                    stations.push(StationMeta {
                        id: f.properties.station_identifier,
                        name: f.properties.name,
                        lat: slat,
                        lon: slon,
                        elevation_ft: elev_ft,
                        distance_mi: round1(haversine_mi(self.lat, self.lon, slat, slon)),
                    });
                }
            }
        }
        stations.sort_by(|a, b| a.distance_mi.total_cmp(&b.distance_mi));

        Some(NwsStatic {
            city,
            state,
            office,
            grid,
            radar,
            stations,
        })
    }

    fn enrich_station(&self, meta: &StationMeta) -> StationReading {
        let mut r = StationReading::from_meta(meta);
        let url = format!(
            "https://api.weather.gov/stations/{}/observations?limit=5",
            meta.id
        );
        let Some(resp) = self.nws_get::<NwsObsListResp>(&url) else {
            return r;
        };
        // Pick the latest non-null values across the most recent 5 reports
        // because 5-minute ASOS specials often omit temp/pressure.
        for feat in &resp.features {
            let o = &feat.properties;
            if r.temp_f.is_none()
                && let Some(t) = measure_temp_f(o.temperature.as_ref())
            {
                r.temp_f = Some(round1(t));
                if r.observed_at.is_none() {
                    r.observed_at = o.timestamp.clone();
                }
            }
            if r.feels_f.is_none()
                && let Some(f) = measure_temp_f(o.wind_chill.as_ref())
                    .or_else(|| measure_temp_f(o.heat_index.as_ref()))
            {
                r.feels_f = Some(round1(f));
            }
            if r.dew_f.is_none()
                && let Some(d) = measure_temp_f(o.dewpoint.as_ref())
            {
                r.dew_f = Some(round1(d));
            }
            if r.humidity.is_none()
                && let Some(h) = o.relative_humidity.as_ref().and_then(|m| m.value)
            {
                r.humidity = Some(h.round());
            }
            if r.wind_mph.is_none()
                && let Some(w) = measure_speed_mph(o.wind_speed.as_ref())
            {
                r.wind_mph = Some(round1(w));
            }
            if r.gust_mph.is_none()
                && let Some(g) = measure_speed_mph(o.wind_gust.as_ref())
            {
                r.gust_mph = Some(round1(g));
            }
            if r.wind_from.is_none()
                && let Some(dir) = o.wind_direction.as_ref().and_then(|m| m.value)
            {
                r.wind_from = Some(dir.round());
            }
            if r.pressure_inhg.is_none()
                && let Some(p) = measure_pressure_inhg(o.barometric_pressure.as_ref())
                    .or_else(|| measure_pressure_inhg(o.sea_level_pressure.as_ref()))
            {
                r.pressure_inhg = Some(round2(p));
            }
            if r.visibility_mi.is_none()
                && let Some(v) = measure_dist_mi(o.visibility.as_ref())
            {
                r.visibility_mi = Some(round1(v));
            }
            if r.text.is_none()
                && let Some(ref txt) = o.text_description
                && !txt.trim().is_empty()
            {
                r.text = Some(txt.trim().to_owned());
            }
            if r.observed_at.is_none() && o.timestamp.is_some() {
                r.observed_at = o.timestamp.clone();
            }
        }
        r
    }

    fn fetch_alerts(&self) -> Vec<Alert> {
        let url = format!(
            "https://api.weather.gov/alerts/active?point={:.4},{:.4}",
            self.lat, self.lon
        );
        let Some(resp) = self.nws_get::<NwsAlertsResp>(&url) else {
            return Vec::new();
        };
        resp.features
            .into_iter()
            .filter_map(|f| {
                let p = f.properties;
                let event = p.event?;
                Some(Alert {
                    headline: p.headline.unwrap_or_else(|| event.clone()),
                    event,
                    severity: p.severity.unwrap_or_else(|| "Unknown".to_owned()),
                    ends: p.ends,
                    area: p.area_desc,
                })
            })
            .collect()
    }
}

impl StationReading {
    fn from_meta(m: &StationMeta) -> Self {
        Self {
            id: m.id.clone(),
            name: m.name.clone(),
            lat: m.lat,
            lon: m.lon,
            elevation_ft: m.elevation_ft,
            distance_mi: m.distance_mi,
            temp_f: None,
            feels_f: None,
            dew_f: None,
            humidity: None,
            wind_mph: None,
            gust_mph: None,
            wind_from: None,
            pressure_inhg: None,
            visibility_mi: None,
            text: None,
            observed_at: None,
        }
    }
}

fn measure_temp_f(m: Option<&NwsMeasure>) -> Option<f64> {
    let m = m?;
    let v = m.value?;
    match m.unit_code.as_deref() {
        Some(u) if u.ends_with("degF") => Some(v),
        _ => Some(v * 9.0 / 5.0 + 32.0),
    }
}

fn measure_speed_mph(m: Option<&NwsMeasure>) -> Option<f64> {
    let m = m?;
    let v = m.value?;
    match m.unit_code.as_deref() {
        Some(u) if u.ends_with("m_s-1") => Some(v * 2.236_936),
        Some(u) if u.ends_with("kt") || u.ends_with("kn") => Some(v * 1.150_779),
        _ => Some(v * 0.621_371), // NWS default is wmoUnit:km_h-1
    }
}

fn measure_pressure_inhg(m: Option<&NwsMeasure>) -> Option<f64> {
    let m = m?;
    let v = m.value?;
    // Pa -> inHg (1 inHg = 3386.389 Pa); hPa if < 2000
    if v > 2000.0 {
        Some(v / 3386.389)
    } else {
        Some(v * 0.029_530)
    }
}

fn measure_dist_mi(m: Option<&NwsMeasure>) -> Option<f64> {
    let m = m?;
    let v = m.value?;
    Some(v / 1609.344)
}

fn haversine_mi(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let r = 3958.7613_f64;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().atan2((1.0 - a).max(0.0).sqrt())
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn read(a: Answer, req_lat: f64, req_lon: f64, zone: &str) -> Report {
    let h = a.hourly;
    let hours = (0..h.time.len())
        .filter_map(|i| {
            let temp = *h.temperature_2m.get(i)?;
            Some(Hour {
                time: h.time.get(i)?.clone(),
                temp,
                feels: h
                    .apparent_temperature
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(temp),
                code: *h.weather_code.get(i)?,
                day: *h.is_day.get(i)? == 1,
                rain: h.precipitation_probability.get(i).copied().flatten(),
                precip_in: h.precipitation.get(i).copied().flatten().unwrap_or(0.0),
                snow_in: h.snowfall.get(i).copied().flatten().unwrap_or(0.0),
                wind: h.wind_speed_10m.get(i).copied().flatten().unwrap_or(0.0),
                gust: h.wind_gusts_10m.get(i).copied().flatten().unwrap_or(0.0),
                wind_from: h
                    .wind_direction_10m
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(0.0),
                humidity: h
                    .relative_humidity_2m
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(0.0),
                dew: h.dew_point_2m.get(i).copied().flatten().unwrap_or(0.0),
                uv: h.uv_index.get(i).copied().flatten().unwrap_or(0.0),
                clouds: h.cloud_cover.get(i).copied().flatten().unwrap_or(0.0),
            })
        })
        .collect();

    let minutely = match a.minutely_15 {
        Some(m) => (0..m.time.len())
            .filter_map(|i| {
                let temp = m
                    .temperature_2m
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(a.current.temperature_2m);
                Some(MinutePoint {
                    time: m.time.get(i)?.clone(),
                    precip_in: m.precipitation.get(i).copied().flatten().unwrap_or(0.0),
                    rain_in: m.rain.get(i).copied().flatten().unwrap_or(0.0),
                    snow_in: m.snowfall.get(i).copied().flatten().unwrap_or(0.0),
                    temp,
                    feels: m
                        .apparent_temperature
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(temp),
                    code: m
                        .weather_code
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(a.current.weather_code),
                })
            })
            .collect(),
        None => Vec::new(),
    };

    let d = a.daily;
    let days = (0..d.time.len())
        .filter_map(|i| {
            let high = *d.temperature_2m_max.get(i)?;
            let low = *d.temperature_2m_min.get(i)?;
            Some(Day {
                date: d.time.get(i)?.clone(),
                code: *d.weather_code.get(i)?,
                high,
                low,
                feels_high: d
                    .apparent_temperature_max
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(high),
                feels_low: d
                    .apparent_temperature_min
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(low),
                rain: d.precipitation_probability_max.get(i).copied().flatten(),
                fall: d.precipitation_sum.get(i).copied().flatten().unwrap_or(0.0),
                snow_in: d.snowfall_sum.get(i).copied().flatten().unwrap_or(0.0),
                precip_hours: d
                    .precipitation_hours
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(0.0),
                wind_max: d
                    .wind_speed_10m_max
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(0.0),
                gust_max: d
                    .wind_gusts_10m_max
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(0.0),
                sunrise: d.sunrise.get(i)?.clone(),
                sunset: d.sunset.get(i)?.clone(),
                uv: d.uv_index_max.get(i).copied().flatten(),
            })
        })
        .collect();

    let c = a.current;
    let grid_lat = if a.latitude != 0.0 {
        a.latitude
    } else {
        req_lat
    };
    let grid_lon = if a.longitude != 0.0 {
        a.longitude
    } else {
        req_lon
    };
    Report {
        now: Now {
            temp: c.temperature_2m,
            feels: c.apparent_temperature,
            code: c.weather_code,
            day: c.is_day == 1,
            humidity: c.relative_humidity_2m,
            dew: c.dew_point_2m,
            wind: c.wind_speed_10m,
            gust: c.wind_gusts_10m,
            from: c.wind_direction_10m,
            uv: c.uv_index,
            pressure_inhg: c.surface_pressure.map(|hpa| round2(hpa * 0.029_530)),
            cloud_cover: c.cloud_cover,
            visibility_mi: c.visibility.map(|m| round1(m / 1609.344)),
            precip_in: c.precipitation.unwrap_or(0.0),
            observed_at: c.time,
        },
        hours,
        days,
        minutely,
        location: Location {
            lat: req_lat,
            lon: req_lon,
            zone: zone.to_owned(),
            grid_lat,
            grid_lon,
            grid_distance_mi: round1(haversine_mi(req_lat, req_lon, grid_lat, grid_lon)),
            elevation_ft: (a.elevation * 3.28084).round(),
            model: "Open-Meteo (HRRR 3km / GFS / ECMWF)".to_owned(),
        },
        stations: None,
        alerts: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_reads_into_now_hours_minutely_and_days() {
        let a: Answer = serde_json::from_str(
            r#"{"latitude":51.49,"longitude":-0.02,"elevation":12.0,
                "current":{"time":"2026-10-16T14:00","temperature_2m":58.3,"apparent_temperature":55.1,"weather_code":2,"is_day":1,
                  "relative_humidity_2m":64,"dew_point_2m":32.8,"wind_speed_10m":1.8,"wind_gusts_10m":2.9,"wind_direction_10m":211,"uv_index":3.4,
                  "surface_pressure":1016.2,"cloud_cover":35,"visibility":16093.44,"precipitation":0.0},
                "minutely_15":{"time":["2026-10-16T14:00","2026-10-16T14:15"],"precipitation":[0.0,0.02],"rain":[0.0,0.02],"snowfall":[0.0,0.0],"temperature_2m":[58.3,58.1],"apparent_temperature":[55.1,54.8],"weather_code":[2,61]},
                "hourly":{"time":["2026-10-16T14:00","2026-10-16T15:00"],"temperature_2m":[58.3,57.0],"apparent_temperature":[55.1,53.9],"weather_code":[2,3],"is_day":[1,1],"precipitation_probability":[0,null],"precipitation":[0.0,0.04]},
                "daily":{"time":["2026-10-16","2026-10-17"],"weather_code":[2,61],"temperature_2m_max":[61.0,55.2],"temperature_2m_min":[44.1,47.0],"apparent_temperature_max":[59.0,51.2],"apparent_temperature_min":[41.0,43.0],"precipitation_probability_max":[5,null],
                  "precipitation_sum":[0.0,0.31],"snowfall_sum":[0.0,0.0],"precipitation_hours":[0.0,3.0],"wind_speed_10m_max":[10.0,15.5],"wind_gusts_10m_max":[18.0,26.0],"sunrise":["2026-10-16T07:00","2026-10-17T07:01"],"sunset":["2026-10-16T17:55","2026-10-17T17:53"],"uv_index_max":[4.25,null]}}"#,
        )
        .unwrap();
        let r = read(a, 51.48, -0.01, "Europe/London");
        assert_eq!(r.now.code, 2);
        assert!(r.now.day);
        assert_eq!(r.now.pressure_inhg, Some(30.01));
        assert_eq!(r.now.visibility_mi, Some(10.0));
        assert_eq!(r.minutely.len(), 2);
        assert_eq!(r.minutely[1].precip_in, 0.02);
        assert_eq!(r.days.len(), 2);
        assert_eq!(r.days[1].code, 61);
        assert_eq!(r.days[1].rain, None);
        assert_eq!(r.days[1].fall, 0.31);
        assert_eq!(r.days[1].feels_high, 51.2);
        assert_eq!(r.hours.len(), 2);
        assert_eq!(r.hours[1].rain, None);
        assert_eq!(r.hours[1].feels, 53.9);
        assert_eq!(r.now.from, 211.0);
        assert!(r.location.grid_distance_mi < 2.0);
    }

    #[test]
    fn unit_conversions_and_haversine_work() {
        assert!((haversine_mi(51.48, -0.01, 51.48, -0.01)).abs() < 1e-6);
        assert!((haversine_mi(40.0, -75.0, 41.0, -75.0) - 69.09).abs() < 0.2);
        let kmh = NwsMeasure {
            unit_code: Some("wmoUnit:km_h-1".to_owned()),
            value: Some(16.0934),
        };
        assert!((measure_speed_mph(Some(&kmh)).unwrap() - 10.0).abs() < 0.05);
        let ms = NwsMeasure {
            unit_code: Some("wmoUnit:m_s-1".to_owned()),
            value: Some(10.0),
        };
        assert!((measure_speed_mph(Some(&ms)).unwrap() - 22.37).abs() < 0.05);
        let pa = NwsMeasure {
            unit_code: Some("wmoUnit:Pa".to_owned()),
            value: Some(101_325.0),
        };
        assert!((measure_pressure_inhg(Some(&pa)).unwrap() - 29.92).abs() < 0.02);
    }
}
