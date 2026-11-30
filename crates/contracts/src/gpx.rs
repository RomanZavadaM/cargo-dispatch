//! The route line from a GPX file exported by a map service or a navigator.
//!
//! Only the points of the line are read. Times, heights and turn instructions
//! of the file are ignored.

use crate::{TripRoadGeometry, TripRoadGeometryPoint, TripRoutingIdentity};

/// A larger file is not a route.
pub const GPX_FILE_LIMIT: usize = 16 * 1024 * 1024;
/// A longer line is thinned: it travels to the driver with every update.
pub const GPX_LINE_POINTS: usize = 5_000;

const EARTH_RADIUS_M: f64 = 6_371_008.8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpxRoute {
    pub geometry: TripRoadGeometry,
    /// Measured along every point of the file.
    pub distance_m: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpxError {
    TooLarge,
    NotGpx,
    BadPoint,
    NoLine,
}

impl core::fmt::Display for GpxError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::TooLarge => "the file is larger than 16 MB",
            Self::NotGpx => "it is not a GPX file",
            Self::BadPoint => "a point has no readable coordinates",
            Self::NoLine => "there is no route line in it",
        })
    }
}

impl std::error::Error for GpxError {}

/// The route line of a GPX file: its track, or its route when there is no track.
pub fn read_gpx(text: &str) -> Result<GpxRoute, GpxError> {
    if text.len() > GPX_FILE_LIMIT {
        return Err(GpxError::TooLarge);
    }
    let mut root = None;
    let mut track = Vec::new();
    let mut route = Vec::new();
    for tag in Tags(text) {
        match tag.name {
            "gpx" if root.is_none() => {
                root = Some((tag.attribute("version"), tag.attribute("creator")));
            }
            _ if root.is_none() => return Err(GpxError::NotGpx),
            "trkpt" => track.push(point(&tag)?),
            "rtept" => route.push(point(&tag)?),
            _ => {}
        }
    }
    let Some((version, creator)) = root else {
        return Err(GpxError::NotGpx);
    };
    let line = if track.len() >= 2 { track } else { route };
    if line.len() < 2 {
        return Err(GpxError::NoLine);
    }
    let meters: f64 = line.windows(2).map(|pair| between(pair[0], pair[1])).sum();
    let named = |value: Option<&str>, otherwise: &str| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(otherwise)
            .chars()
            .take(80)
            .collect::<String>()
    };
    Ok(GpxRoute {
        geometry: TripRoadGeometry {
            routing: TripRoutingIdentity {
                engine: "gpx".to_owned(),
                engine_version: named(version, "1.1"),
                map_dataset_id: named(creator, "unknown"),
                profile_fingerprint: "imported".to_owned(),
            },
            points: thinned(line),
        },
        distance_m: (meters.round() as u32).max(1),
    })
}

/// Keeps the first and the last point and spreads the rest evenly.
fn thinned(line: Vec<TripRoadGeometryPoint>) -> Vec<TripRoadGeometryPoint> {
    if line.len() <= GPX_LINE_POINTS {
        return line;
    }
    let last = line.len() - 1;
    (0..GPX_LINE_POINTS)
        .map(|index| line[index * last / (GPX_LINE_POINTS - 1)])
        .collect()
}

/// Great-circle distance in metres.
fn between(from: TripRoadGeometryPoint, to: TripRoadGeometryPoint) -> f64 {
    let (first, second) = (from.latitude().to_radians(), to.latitude().to_radians());
    let turn = (to.longitude() - from.longitude()).to_radians();
    let half = ((second - first) / 2.0).sin().powi(2)
        + first.cos() * second.cos() * (turn / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_M * half.sqrt().min(1.0).asin()
}

fn point(tag: &Tag<'_>) -> Result<TripRoadGeometryPoint, GpxError> {
    let read = |name: &str, limit: f64| {
        tag.attribute(name)
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && value.abs() <= limit)
            .map(|value| (value * 10_000_000.0).round() as i32)
            .ok_or(GpxError::BadPoint)
    };
    Ok(TripRoadGeometryPoint {
        latitude_e7: read("lat", 90.0)?,
        longitude_e7: read("lon", 180.0)?,
    })
}

/// An opening tag: its name without a namespace and the text of its attributes.
struct Tag<'a> {
    name: &'a str,
    attributes: &'a str,
}

impl<'a> Tag<'a> {
    fn attribute(&self, wanted: &str) -> Option<&'a str> {
        let mut rest = self.attributes;
        loop {
            let (name, after) = rest.split_once('=')?;
            let after = after.trim_start();
            let quote = after.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
            let (value, next) = after[1..].split_once(quote)?;
            if name.trim() == wanted {
                return Some(value);
            }
            rest = next;
        }
    }
}

/// The opening tags of an XML text; comments and other markup are passed over.
struct Tags<'a>(&'a str);

impl<'a> Iterator for Tags<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        loop {
            let start = self.0.find('<')?;
            let rest = &self.0[start + 1..];
            let skipped_until = if rest.starts_with("!--") {
                Some("-->")
            } else if rest.starts_with("![CDATA[") {
                Some("]]>")
            } else if rest.starts_with(['!', '?', '/']) {
                Some(">")
            } else {
                None
            };
            if let Some(end) = skipped_until {
                let at = rest.find(end)?;
                self.0 = &rest[at + end.len()..];
                continue;
            }
            // The tag ends at the first `>` outside quotes.
            let mut quoted = None;
            let mut end = None;
            for (at, ch) in rest.char_indices() {
                match quoted {
                    Some(open) if ch == open => quoted = None,
                    Some(_) => {}
                    None if matches!(ch, '"' | '\'') => quoted = Some(ch),
                    None if ch == '>' => {
                        end = Some(at);
                        break;
                    }
                    None => {}
                }
            }
            let end = end?;
            self.0 = &rest[end + 1..];
            let body = rest[..end].trim_end_matches('/');
            let split = body.find(char::is_whitespace).unwrap_or(body.len());
            let (name, attributes) = body.split_at(split);
            let name = name.rsplit(':').next().unwrap_or(name);
            return Some(Tag { name, attributes });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate_trip_road_geometry;

    // All coordinates here are invented.
    const TRACK: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- <trkpt lat="1" lon="1"/> inside a comment is not a point -->
<gpx xmlns="http://www.topografix.com/GPX/1/1" creator="Synthetic > Maps" version="1.1">
  <metadata><name><![CDATA[<trkpt lat="2" lon="2"/>]]></name></metadata>
  <rte><rtept lat="10.0" lon="10.0"/><rtept lat="11.0" lon="11.0"/></rte>
  <trk><trkseg>
    <trkpt lat="50.0" lon="30.0"><ele>100</ele></trkpt>
    <trkpt lon='30.1' lat='50.0'/>
  </trkseg></trk>
</gpx>"#;

    #[test]
    fn the_track_becomes_the_road_line() {
        let route = read_gpx(TRACK).expect("track");
        assert_eq!(route.geometry.routing.engine, "gpx");
        assert_eq!(route.geometry.routing.map_dataset_id, "Synthetic > Maps");
        assert_eq!(route.geometry.points.len(), 2);
        assert_eq!(route.geometry.points[1].longitude_e7, 301_000_000);
        // A tenth of a degree of longitude at 50° north is about 7.15 km.
        assert!((7_130..7_170).contains(&route.distance_m));
        assert_eq!(validate_trip_road_geometry(&route.geometry), Ok(()));
    }

    #[test]
    fn a_route_is_used_when_there_is_no_track() {
        let text = r#"<g:gpx xmlns:g="x"><g:rte>
            <g:rtept lat="50.0" lon="30.0"/><g:rtept lat="50.1" lon="30.0"/>
        </g:rte></g:gpx>"#;
        let route = read_gpx(text).expect("route");
        assert_eq!(route.geometry.routing.map_dataset_id, "unknown");
        assert!((11_100..11_140).contains(&route.distance_m));
    }

    #[test]
    fn unusable_files_are_refused() {
        assert_eq!(read_gpx("{}"), Err(GpxError::NotGpx));
        assert_eq!(read_gpx("<kml><trkpt/></kml>"), Err(GpxError::NotGpx));
        assert_eq!(
            read_gpx(r#"<gpx><wpt lat="50" lon="30"/></gpx>"#),
            Err(GpxError::NoLine)
        );
        assert_eq!(
            read_gpx(r#"<gpx><trkpt lat="95" lon="30"/></gpx>"#),
            Err(GpxError::BadPoint)
        );
        assert_eq!(
            read_gpx(&" ".repeat(GPX_FILE_LIMIT + 1)),
            Err(GpxError::TooLarge)
        );
    }

    #[test]
    fn a_long_line_is_thinned_but_measured_in_full() {
        let points: String = (0..GPX_LINE_POINTS * 3)
            .map(|index| {
                let side = if index % 2 == 0 { "30.0" } else { "30.001" };
                format!(r#"<trkpt lat="50.{index:06}" lon="{side}"/>"#)
            })
            .collect();
        let route = read_gpx(&format!("<gpx>{points}</gpx>")).expect("long track");
        assert_eq!(route.geometry.points.len(), GPX_LINE_POINTS);
        assert_eq!(route.geometry.points[0].latitude_e7, 500_000_000);
        assert_eq!(
            route.geometry.points[GPX_LINE_POINTS - 1].latitude_e7,
            500_149_990
        );
        // Every zigzag of the file counts: about 72 m a step.
        assert!(route.distance_m > 1_000_000);
    }
}
