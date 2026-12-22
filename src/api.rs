//! The house's HTTP API, version 1, and the pages served beside it. Every
//! screen reads the house only through `/api/v1`; each route is a thin
//! call into one module.
//!
//! - `GET /api/v1/health`: `{boot, modules: [Health]}`.
//! - `GET /api/v1/photos`: `{photos: [id]}`; `GET /api/v1/photos/{id}`: JPEG.
//! - `GET /api/v1/weather`, `/air`, `/calendar`: each module's reading.
//! - `GET /api/v1/cameras`; `/cameras/{id}/snapshot.jpg?h=`;
//!   `/cameras/{id}/live.mp4`; `POST /cameras/{id}/turn/{left|right|up|down}`.
//! - `GET /api/v1/events?camera=&after=&before=&severity=&limit=`;
//!   `/events/{id}`; `/events/{id}/thumbnail.webp`; `/events/{id}/clip.mp4`.
//!
//! A module the host has not configured answers 404.

use std::sync::Arc;

use serde_json::json;

use crate::App;
use crate::cameras::{self, Way};
use crate::core::Fault;
use crate::http::{Request, Response};

fn static_asset(req: &Request, boot: u64, kind: &str, body: &'static [u8]) -> Response {
    let etag = format!("\"b{boot}\"");
    if req.etag_matches(&etag) {
        return Response::not_modified(&etag, "no-cache");
    }
    Response::static_bytes(200, kind, body)
        .cache("no-cache")
        .etag(&etag)
}

/// A wall frame's page: the photos, the time, the week's calendar, the
/// forecast, the air indoors and the cameras.
fn frame(req: &Request, boot: u64) -> Response {
    static_asset(
        req,
        boot,
        "text/html; charset=utf-8",
        include_bytes!("ui/frame.html"),
    )
}

/// The interactive home console (`home.su.is`): live cameras, scrubbable
/// timeline, event review, pan/tilt, weather, indoor air and calendar.
fn home(req: &Request, boot: u64) -> Response {
    static_asset(
        req,
        boot,
        "text/html; charset=utf-8",
        include_bytes!("ui/home.html"),
    )
}

/// Shared WebRTC / MSE / MP4 live video player used by `home.html` and `frame.html`.
fn player_js(req: Option<&Request>, boot: u64) -> Response {
    if let Some(req) = req {
        return static_asset(
            req,
            boot,
            "application/javascript; charset=utf-8",
            include_bytes!("ui/player.js"),
        );
    }
    Response::static_bytes(
        200,
        "application/javascript; charset=utf-8",
        include_bytes!("ui/player.js"),
    )
    .cache("no-cache")
}

pub fn failed(f: Fault) -> Response {
    match f {
        Fault::Unknown(s) => Response::text(404, &s),
        Fault::Invalid(s) => Response::text(400, &s),
        Fault::Unavailable(s) => {
            eprintln!("{s}");
            Response::text(502, "unavailable")
        }
    }
}

fn absent(module: &str) -> Fault {
    Fault::Unknown(format!("this house has no {module}"))
}

/// A module's answer as JSON, or its failure.
fn answer<T: serde::Serialize>(r: Result<T, Fault>) -> Response {
    r.map_or_else(failed, |v| Response::json(&v))
}

fn answer_arc<T: serde::Serialize>(r: Result<Arc<T>, Fault>) -> Response {
    r.map_or_else(failed, |v| Response::json(&*v))
}

pub fn route(app: &Arc<App>, req: &Request) -> Response {
    let parts: Vec<&str> = req.path.trim_matches('/').split('/').collect();
    let get = req.method == "GET" || req.method == "HEAD";
    match (req.method.as_str(), &parts[..]) {
        (_, [""]) if get => frame(req, app.boot),
        (_, ["home"]) if get => home(req, app.boot),
        (_, ["static", "player.js"]) if get => player_js(Some(req), app.boot),
        ("POST", ["mcp"]) => crate::mcp::post(app, req),
        (_, ["mcp"]) => Response::empty(405),
        // The frame's page before this service polled here for its server's
        // start time and reloads when it changes; answering it lets the
        // frame on the wall load the new page by itself. Remove once the
        // frame shows the page that reads /api/v1/health.
        (_, ["api", "board"]) if get => Response::json(&json!({ "boot": app.boot })),
        (_, ["api", "v1", rest @ ..]) => v1(app, req, rest),
        _ => Response::empty(404),
    }
}

fn v1(app: &Arc<App>, req: &Request, parts: &[&str]) -> Response {
    if req.method == "POST" && !req.same_origin(app.public.as_deref()) {
        return Response::empty(403);
    }
    let get = req.method == "GET" || req.method == "HEAD";
    let cams = || app.cameras.as_ref().ok_or_else(|| absent("cameras"));
    match (req.method.as_str(), parts) {
        (_, ["health"]) if get => Response::json(&json!({
            "boot": app.boot,
            "modules": app.health(),
        })),
        (_, ["photos"]) if get => answer(
            app.photos
                .as_ref()
                .ok_or_else(|| absent("photos"))
                .and_then(crate::photos::Photos::ids_swr)
                .map(|ids| json!({ "photos": ids })),
        ),
        (_, ["photos", id]) if get => match app
            .photos
            .as_ref()
            .ok_or_else(|| absent("photos"))
            .and_then(|p| p.picture(id))
        {
            Ok(jpeg) => {
                Response::bytes(200, "image/jpeg", jpeg).cache("public, max-age=86400, immutable")
            }
            Err(f) => failed(f),
        },
        (_, ["weather"]) if get => answer_arc(
            app.weather
                .as_ref()
                .ok_or_else(|| absent("weather"))
                .and_then(crate::weather::Weather::report_swr),
        ),
        (_, ["air"]) if get => answer_arc(
            app.air
                .as_ref()
                .ok_or_else(|| absent("air"))
                .and_then(crate::air::Air::reading_swr),
        ),
        (_, ["calendar"]) if get => answer(
            app.calendar
                .as_ref()
                .ok_or_else(|| absent("calendar"))
                .and_then(crate::calendar::Calendar::upcoming_swr)
                .map(|events| json!({ "days": crate::calendar::AHEAD, "events": &*events })),
        ),
        (_, ["cameras"]) if get => answer(cams().map(|c| c.list().to_vec())),
        (_, ["cameras", id, "snapshot.jpg"]) if get => {
            let h = req.number("h").map(|h| h as u32);
            match cams().and_then(|c| c.snapshot_shared(id, h)) {
                Ok(jpeg) => Response::shared(200, "image/jpeg", jpeg).cache("no-store"),
                Err(f) => failed(f),
            }
        }
        (_, ["cameras", id, "live.mp4"]) if get => {
            let hd = matches!(req.query("hd"), Some("1" | "true"));
            stream(cams().and_then(|c| c.live(id, hd)), "no-store")
        }
        (_, ["cameras", id, "timeline"]) if get => {
            let now = crate::core::now();
            let before = req.number("before").unwrap_or(now);
            let after = req.number("after").unwrap_or(before - 86400.0);
            answer_arc(cams().and_then(|c| c.timeline_shared(id, after, before)))
        }
        (_, ["cameras", id, "clip.mp4"]) if get => {
            let (Some(start), Some(end)) = (req.number("start"), req.number("end")) else {
                return failed(Fault::Invalid("start and end are required".to_owned()));
            };
            stream(
                cams().and_then(|c| c.range_clip(id, start, end)),
                "max-age=3600",
            )
        }
        ("POST", ["cameras", id, "turn", "stop"]) => match cams().and_then(|c| c.stop_now(id)) {
            Ok(()) => Response::empty(204),
            Err(f) => failed(f),
        },
        ("POST", ["cameras", id, "turn", way]) => {
            let Some(way) = Way::parse(way) else {
                return Response::empty(404);
            };
            match nudge(app, id, way) {
                Ok(()) => Response::empty(204),
                Err(f) => failed(f),
            }
        }
        (_, ["events"]) if get => {
            let q = cameras::Query {
                camera: req.query("camera").map(str::to_owned),
                after: req.number("after"),
                before: req.number("before"),
                severity: req.query("severity").map(str::to_owned),
                limit: req.number("limit").map(|l| l as u32),
            };
            answer_arc(cams().and_then(|c| c.events_shared(&q)))
        }
        (_, ["events", id]) if get => answer(cams().and_then(|c| c.event(id))),
        ("POST", ["events", id, "reviewed"]) => match cams().and_then(|c| c.mark_reviewed(id)) {
            Ok(()) => Response::empty(204),
            Err(f) => failed(f),
        },
        (_, ["events", id, "thumbnail.webp"]) if get => {
            match cams().and_then(|c| c.thumbnail_shared(id)) {
                // A review item's picture never changes.
                Ok(webp) => Response::shared(200, "image/webp", webp)
                    .cache("public, max-age=604800, immutable"),
                Err(f) => failed(f),
            }
        }
        (_, ["events", id, "clip.mp4"]) if get => {
            stream(cams().and_then(|c| c.clip(id)), "max-age=3600")
        }
        _ => Response::empty(404),
    }
}

fn stream(s: Result<cameras::Stream, Fault>, cache: &str) -> Response {
    match s {
        Ok(s) => {
            let length = s.length.and_then(|l| l.parse().ok());
            Response::stream(&s.kind, s.body, length).cache(cache)
        }
        Err(f) => failed(f),
    }
}

/// Turns a camera for NUDGE, then stops it, unless a later move came
/// first. A screen repeats the move while an arrow is held, so the stop
/// always comes from here and a dropped connection cannot leave a camera
/// turning.
pub fn nudge(app: &Arc<App>, id: &str, way: Way) -> Result<(), Fault> {
    let cams = app.cameras.as_ref().ok_or_else(|| absent("cameras"))?;
    let this = cams.turn(id, way)?;
    let (a, id) = (app.clone(), id.to_owned());
    std::thread::spawn(move || {
        std::thread::sleep(cameras::NUDGE);
        let cams = a.cameras.as_ref().expect("checked above");
        if let Err(e) = cams.stop(&id, this) {
            eprintln!("{e}");
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Body;

    #[test]
    fn static_player_js_served_and_referenced() {
        let resp = player_js(None, 1);
        assert_eq!(resp.status, 200);
        assert!(
            resp.headers
                .iter()
                .any(|(k, v)| *k == "Content-Type" && v.contains("javascript"))
        );
        let Body::Static(bytes) = resp.body else {
            panic!("expected static bytes body for player.js");
        };
        let js = std::str::from_utf8(bytes).unwrap();
        assert!(js.contains("HobPlayer"));
        assert!(include_str!("ui/home.html").contains("/static/player.js"));
        assert!(include_str!("ui/frame.html").contains("/static/player.js"));
        let cameras = include_str!("ui/cameras.html").replace("/*HOB_PLAYER*/", js);
        assert!(!cameras.contains("/*HOB_PLAYER*/"));
        assert!(cameras.contains("HobPlayer"));
    }
}
