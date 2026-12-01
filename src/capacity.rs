use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapacityBytes {
    pub total: Option<u64>,
    pub used: Option<u64>,
    pub free: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpacePressure {
    Unknown,
    Normal,
    Low,
    Critical,
    Full,
}

/// A quota breakdown, not a classification of files or backup repositories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Breakdown {
    pub total: u64,
    pub used: Option<u64>,
    pub available: Option<u64>,
    pub unclassified: u64,
}

impl CapacityBytes {
    pub fn breakdown(&self) -> std::result::Result<Breakdown, &'static str> {
        let total = self
            .total
            .filter(|value| *value > 0)
            .ok_or("A capacity bar needs a reported total greater than zero.")?;
        if self.used.is_none() && self.free.is_none() {
            return Err("The provider has not reported used or available space.");
        }
        let known = u128::from(self.used.unwrap_or(0)) + u128::from(self.free.unwrap_or(0));
        if known > u128::from(total) {
            return Err(
                "Reported used and available values exceed the total. The bar is hidden rather than showing inconsistent proportions.",
            );
        }
        Ok(Breakdown {
            total,
            used: self.used,
            available: self.free,
            unclassified: total - known as u64,
        })
    }

    /// Use reported free space, not total minus used: providers can reserve capacity.
    pub fn pressure(&self) -> SpacePressure {
        let Some(free) = self.free else {
            return SpacePressure::Unknown;
        };
        if free == 0 {
            return SpacePressure::Full;
        }
        let Some(total) = self.total.filter(|total| *total > 0 && free <= *total) else {
            return SpacePressure::Unknown;
        };
        let percent_numerator = u128::from(free) * 100;
        if percent_numerator <= u128::from(total) * 5 {
            SpacePressure::Critical
        } else if percent_numerator <= u128::from(total) * 10 {
            SpacePressure::Low
        } else {
            SpacePressure::Normal
        }
    }
    pub fn fraction(&self) -> Option<f32> {
        match (self.used, self.total) {
            (Some(u), Some(t)) if t > 0 => Some((u as f64 / t as f64).clamp(0., 1.) as f32),
            _ => None,
        }
    }
}
/// POSIX df -k reports 1024-byte blocks, independently of locale and human rounding.
pub fn parse_df_k(text: &str) -> Result<CapacityBytes> {
    let rows: Vec<_> = text
        .lines()
        .filter_map(|line| {
            let f: Vec<_> = line.split_whitespace().collect();
            if f.len() < 6
                || !f[4]
                    .strip_suffix('%')
                    .is_some_and(|s| s.parse::<u32>().is_ok())
            {
                return None;
            }
            Some((
                f[1].parse::<u64>(),
                f[2].parse::<u64>(),
                f[3].parse::<u64>(),
            ))
        })
        .collect();
    ensure!(
        rows.len() == 1,
        "Expected one storage quota row, received {}. Refusing to guess which filesystem represents this provider.",
        rows.len()
    );
    let (total, used, free) = &rows[0];
    let blocks = |v: &std::result::Result<u64, std::num::ParseIntError>| -> Result<u64> {
        v.as_ref()
            .map_err(|e| anyhow::anyhow!("Invalid capacity counter: {e}"))?
            .checked_mul(1024)
            .context("Capacity counter overflow")
    };
    let result = CapacityBytes {
        total: Some(blocks(total)?),
        used: Some(blocks(used)?),
        free: Some(blocks(free)?),
    };
    ensure!(
        result.used <= result.total && result.free <= result.total,
        "Inconsistent provider capacity counters"
    );
    Ok(result)
}
pub fn parse_rclone(text: &str) -> Result<CapacityBytes> {
    let value: CapacityBytes =
        serde_json::from_str(text).context("Invalid rclone quota response")?;
    ensure!(
        value.total.is_some() || value.used.is_some() || value.free.is_some(),
        "Provider did not report quota counters"
    );
    Ok(value)
}
pub fn format_bytes(bytes: Option<u64>, binary: bool) -> String {
    let Some(bytes) = bytes else {
        return "Unavailable".into();
    };
    let units = if binary {
        ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"]
    } else {
        ["B", "kB", "MB", "GB", "TB", "PB", "EB"]
    };
    let base = if binary { 1024. } else { 1000. };
    let mut value = bytes as f64;
    let mut i = 0;
    while value >= base && i < units.len() - 1 {
        value /= base;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", units[i])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn breakdown_preserves_missing_values_and_exposes_reserved_remainder() {
        let capacity = CapacityBytes {
            total: Some(100),
            used: Some(30),
            free: Some(60),
        };
        assert_eq!(
            capacity.breakdown().unwrap(),
            Breakdown {
                total: 100,
                used: Some(30),
                available: Some(60),
                unclassified: 10
            }
        );
        let partial = CapacityBytes {
            used: None,
            ..capacity.clone()
        }
        .breakdown()
        .unwrap();
        assert_eq!(partial.used, None);
        assert_eq!(partial.available, Some(60));
        assert_eq!(partial.unclassified, 40);
        let partial = CapacityBytes {
            free: None,
            ..capacity
        }
        .breakdown()
        .unwrap();
        assert_eq!(partial.available, None);
        assert_eq!(partial.unclassified, 70);
    }
    #[test]
    fn breakdown_refuses_inconsistent_or_unscalable_counters_without_overflow() {
        for capacity in [
            CapacityBytes {
                total: None,
                used: Some(1),
                free: Some(1),
            },
            CapacityBytes {
                total: Some(0),
                used: Some(0),
                free: Some(0),
            },
            CapacityBytes {
                total: Some(100),
                used: None,
                free: None,
            },
            CapacityBytes {
                total: Some(100),
                used: Some(50),
                free: Some(60),
            },
            CapacityBytes {
                total: Some(u64::MAX),
                used: Some(u64::MAX),
                free: Some(u64::MAX),
            },
        ] {
            assert!(capacity.breakdown().is_err());
        }
        let full = CapacityBytes {
            total: Some(u64::MAX),
            used: Some(u64::MAX),
            free: Some(0),
        }
        .breakdown()
        .unwrap();
        assert_eq!(full.unclassified, 0);
    }
    #[test]
    fn pressure_uses_reported_free_space_without_rounding_or_overflow() {
        let pressure = |total, free| {
            CapacityBytes {
                total,
                used: None,
                free,
            }
            .pressure()
        };
        assert_eq!(pressure(Some(100), Some(0)), SpacePressure::Full);
        assert_eq!(pressure(None, Some(0)), SpacePressure::Full);
        assert_eq!(pressure(Some(100), Some(5)), SpacePressure::Critical);
        assert_eq!(pressure(Some(100), Some(10)), SpacePressure::Low);
        assert_eq!(pressure(Some(100), Some(11)), SpacePressure::Normal);
        assert_eq!(pressure(Some(100), None), SpacePressure::Unknown);
        assert_eq!(pressure(None, Some(10)), SpacePressure::Unknown);
        assert_eq!(pressure(Some(0), Some(1)), SpacePressure::Unknown);
        assert_eq!(pressure(Some(100), Some(101)), SpacePressure::Unknown);
        assert_eq!(
            pressure(Some(u64::MAX), Some(u64::MAX)),
            SpacePressure::Normal
        );
        assert_eq!(pressure(Some(u64::MAX), Some(1)), SpacePressure::Critical);
        assert_eq!(
            CapacityBytes {
                total: Some(100),
                used: Some(1),
                free: Some(5)
            }
            .pressure(),
            SpacePressure::Critical
        );
    }

    #[test]
    fn hetzner_exact_units() {
        let c = parse_df_k("Filesystem 1K-blocks Used Available Use% Mounted on\nu 5368709120 207673472 5161035648 4% /home\n").unwrap();
        assert_eq!(c.total, Some(5_497_558_138_880));
        assert_eq!(format_bytes(c.total, false), "5.50 TB");
        assert_eq!(format_bytes(c.total, true), "5.00 TiB");
        assert_eq!(format_bytes(c.used, true), "198.05 GiB");
        assert_eq!(format_bytes(c.free, false), "5.28 TB");
    }
    #[test]
    fn never_guess_quota_or_missing_values() {
        assert!(parse_df_k("u 1 1 0 100% /\nv 2 1 1 50% /mnt").is_err());
        assert!(parse_df_k("u 18446744073709551615 0 0 0% /").is_err());
        assert!(parse_rclone("{}").is_err());
        assert_eq!(format_bytes(None, false), "Unavailable");
        assert_eq!(parse_rclone("{\"used\":123}").unwrap().total, None);
    }
}
