#![forbid(unsafe_code)]

use core::fmt;

pub mod short_link;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoPoint {
    lat: f64,
    lon: f64,
}

impl GeoPoint {
    pub fn new(lat: f64, lon: f64) -> Result<Self, GeoContractError> {
        if !lat.is_finite() || !(-90.0..=90.0).contains(&lat) {
            return Err(GeoContractError::InvalidLatitude);
        }
        if !lon.is_finite() || !(-180.0..=180.0).contains(&lon) {
            return Err(GeoContractError::InvalidLongitude);
        }
        Ok(Self { lat, lon })
    }

    #[must_use]
    pub const fn lat(self) -> f64 {
        self.lat
    }

    #[must_use]
    pub const fn lon(self) -> f64 {
        self.lon
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeoContractError {
    InvalidLatitude,
    InvalidLongitude,
}

impl fmt::Display for GeoContractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLatitude => {
                formatter.write_str("latitude must be finite and within -90..=90")
            }
            Self::InvalidLongitude => {
                formatter.write_str("longitude must be finite and within -180..=180")
            }
        }
    }
}

impl std::error::Error for GeoContractError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinates_are_validated() {
        assert!(GeoPoint::new(49.0, 24.0).is_ok());
        assert_eq!(
            GeoPoint::new(91.0, 24.0),
            Err(GeoContractError::InvalidLatitude)
        );
        assert_eq!(
            GeoPoint::new(49.0, 181.0),
            Err(GeoContractError::InvalidLongitude)
        );
    }
}
