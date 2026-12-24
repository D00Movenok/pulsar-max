//! The ambient light sensor task: finds the iio device and feeds readings to the controller,
//! which owns the publishing rule.

use std::path::{Path, PathBuf};
use std::time::Duration;

use log::warn;
use max_core::lux::{POLL_MS, SENSOR_NAME, lux, parse_prefix};
use tokio::sync::mpsc::UnboundedSender;

const IIO_DIR: &str = "/sys/bus/iio/devices/";

/// The iio device directory whose `name` is `SENSOR_NAME`, if one is present.
pub fn find() -> Option<PathBuf> {
    std::fs::read_dir(IIO_DIR)
        .ok()?
        .flatten()
        // Hidden entries are never devices.
        .filter(|e| !e.file_name().as_encoded_bytes().starts_with(b"."))
        .map(|e| e.path())
        .find(|dir| {
            std::fs::read_to_string(dir.join("name")).is_ok_and(|name| name.trim() == SENSOR_NAME)
        })
}

/// Polls the sensor at once and then every `POLL_MS`, sending each reading to `tx`; a failed
/// read sends nothing (the last sent value is not repeated) and is warned about once per
/// failure series. Ends when the receiver is gone.
pub fn spawn(dir: PathBuf, tx: UnboundedSender<f32>) {
    tokio::task::spawn_local(async move {
        let mut failed = false;
        loop {
            if tx.is_closed() {
                break;
            }
            match read(&dir).await {
                Some(v) => {
                    failed = false;
                    if tx.send(v).is_err() {
                        break;
                    }
                }
                None if !failed => {
                    warn!("lux: {} unreadable", dir.display());
                    failed = true;
                }
                None => {}
            }
            tokio::time::sleep(Duration::from_millis(POLL_MS)).await;
        }
    });
}

async fn read(dir: &Path) -> Option<f32> {
    let num = |attr: &str| {
        let path = dir.join(attr);
        async move {
            tokio::fs::read_to_string(path)
                .await
                .ok()
                .and_then(|s| parse_prefix(&s))
        }
    };
    // `input` first: a periodic poll then touches one attribute, not four.
    if let Some(v) = num("in_intensity_input").await {
        return lux(Some(v), None, None, None);
    }
    let raw = num("in_intensity_raw").await?;
    lux(
        None,
        Some(raw),
        num("in_intensity_scale").await,
        num("in_intensity_offset").await,
    )
}
