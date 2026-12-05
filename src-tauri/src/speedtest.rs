use futures_util::StreamExt;
use serde::Serialize;
use std::time::{Duration, Instant};

const DOWNLOAD_URL: &str = "https://speed.cloudflare.com/__down";
const UPLOAD_URL: &str = "https://speed.cloudflare.com/__up";
const LATENCY_SAMPLES: usize = 7;
const DOWNLOAD_SAMPLES: usize = 5;
const UPLOAD_SAMPLES: usize = 5;
const LATENCY_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const THROUGHPUT_SAMPLE_INTERVAL: Duration = Duration::from_millis(800);
const DOWNLOAD_BASE_BYTES: usize = 1024 * 1024;
const DOWNLOAD_RAMP_BYTES: usize = 2 * 1024 * 1024;
const UPLOAD_BASE_BYTES: usize = 512 * 1024;
const UPLOAD_RAMP_BYTES: usize = 1024 * 1024;
const RAMP_THRESHOLD_MBPS: f64 = 8.0;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const LATENCY_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Serialize)]
pub struct SpeedTestResult {
    latency_ms: u32,
    latency_min_ms: u32,
    latency_max_ms: u32,
    latency_samples_ms: Vec<f64>,
    latency_sample_times_ms: Vec<u64>,
    download_mbps: f64,
    download_min_mbps: f64,
    download_max_mbps: f64,
    download_spread_pct: f64,
    download_samples_mbps: Vec<f64>,
    download_sample_times_ms: Vec<u64>,
    upload_mbps: f64,
    upload_min_mbps: f64,
    upload_max_mbps: f64,
    upload_spread_pct: f64,
    upload_samples_mbps: Vec<f64>,
    upload_sample_times_ms: Vec<u64>,
    downloaded_bytes: u64,
    uploaded_bytes: u64,
    duration_ms: u64,
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let middle = values.len() / 2;
    if values.len() % 2 == 0 {
        Some((values[middle - 1] + values[middle]) / 2.0)
    } else {
        Some(values[middle])
    }
}

fn min_max(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    let min = values.iter().copied().fold(f64::INFINITY, f64::min);
    let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    Some((min, max))
}

fn spread_percent(values: &[f64]) -> Option<f64> {
    let center = median(values.to_vec())?;
    if center <= 0.0 {
        return None;
    }
    let (min, max) = min_max(values)?;
    Some((max - min) / center * 100.0)
}

async fn consume_limited(
    response: reqwest::Response,
    limit: usize,
    label: &str,
) -> Result<usize, String> {
    let mut stream = response.bytes_stream();
    let mut received = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Не удалось получить данные {label}: {e}"))?;
        received = received
            .checked_add(chunk.len())
            .ok_or_else(|| format!("Слишком большой ответ при {label}."))?;
        if received > limit {
            return Err(format!("Сервер вернул слишком много данных при {label}."));
        }
    }
    Ok(received)
}

async fn measure_latency(
    client: &reqwest::Client,
    test_started: Instant,
) -> Result<Vec<(f64, u64)>, String> {
    let mut samples = Vec::with_capacity(LATENCY_SAMPLES);
    for index in 0..LATENCY_SAMPLES {
        let started = Instant::now();
        let response = client
            .get(format!("{DOWNLOAD_URL}?bytes=0"))
            .timeout(LATENCY_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("Не удалось измерить задержку: {e}"))?
            .error_for_status()
            .map_err(|e| format!("Ошибка сервера при измерении задержки: {e}"))?;
        consume_limited(response, 1024, "измерении задержки").await?;
        samples.push((
            started.elapsed().as_secs_f64() * 1000.0,
            test_started.elapsed().as_millis() as u64,
        ));
        if index + 1 < LATENCY_SAMPLES {
            tokio::time::sleep(LATENCY_SAMPLE_INTERVAL).await;
        }
    }
    Ok(samples)
}

async fn measure_download(client: &reqwest::Client, bytes: usize) -> Result<(f64, u64), String> {
    let started = Instant::now();
    let response = client
        .get(format!("{DOWNLOAD_URL}?bytes={bytes}"))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Не удалось измерить загрузку: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Ошибка сервера при измерении загрузки: {e}"))?;
    let received = consume_limited(response, bytes, "измерении загрузки").await?;
    if received != bytes {
        return Err(format!(
            "Неполная загрузка: получено {received} байт из {bytes}."
        ));
    }
    let seconds = started.elapsed().as_secs_f64().max(f64::EPSILON);
    Ok((
        received as f64 * 8.0 / seconds / 1_000_000.0,
        received as u64,
    ))
}

async fn measure_upload(client: &reqwest::Client, bytes: usize) -> Result<(f64, u64), String> {
    let started = Instant::now();
    let response = client
        .post(UPLOAD_URL)
        .timeout(REQUEST_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(vec![0u8; bytes])
        .send()
        .await
        .map_err(|e| format!("Не удалось измерить отдачу: {e}"))?
        .error_for_status()
        .map_err(|e| format!("Ошибка сервера при измерении отдачи: {e}"))?;
    consume_limited(response, 64 * 1024, "получении ответа после отправки").await?;
    let seconds = started.elapsed().as_secs_f64().max(f64::EPSILON);
    Ok((bytes as f64 * 8.0 / seconds / 1_000_000.0, bytes as u64))
}

#[tauri::command]
pub async fn speed_test() -> Result<SpeedTestResult, String> {
    let test_started = Instant::now();
    let client = reqwest::Client::builder()
        .user_agent(concat!("Bunt/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(LATENCY_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|e| format!("Не удалось подготовить проверку скорости: {e}"))?;

    let latency_samples = measure_latency(&client, test_started).await?;
    let latency_values: Vec<f64> = latency_samples.iter().map(|sample| sample.0).collect();
    let latency_sample_times_ms: Vec<u64> = latency_samples.iter().map(|sample| sample.1).collect();
    let latency_median = median(latency_values.clone()).ok_or("Не удалось измерить задержку.")?;
    let (latency_min, latency_max) =
        min_max(&latency_values).ok_or("Не удалось измерить задержку.")?;

    let mut download_samples: Vec<(f64, u64)> = Vec::with_capacity(DOWNLOAD_SAMPLES);
    let mut download_sample_times_ms = Vec::with_capacity(DOWNLOAD_SAMPLES);
    for index in 0..DOWNLOAD_SAMPLES {
        let bytes = if index > 0 && download_samples[0].0 >= RAMP_THRESHOLD_MBPS {
            DOWNLOAD_RAMP_BYTES
        } else {
            DOWNLOAD_BASE_BYTES
        };
        download_samples.push(measure_download(&client, bytes).await?);
        download_sample_times_ms.push(test_started.elapsed().as_millis() as u64);
        if index + 1 < DOWNLOAD_SAMPLES {
            tokio::time::sleep(THROUGHPUT_SAMPLE_INTERVAL).await;
        }
    }

    let mut upload_samples: Vec<(f64, u64)> = Vec::with_capacity(UPLOAD_SAMPLES);
    let mut upload_sample_times_ms = Vec::with_capacity(UPLOAD_SAMPLES);
    for index in 0..UPLOAD_SAMPLES {
        let bytes = if index > 0 && upload_samples[0].0 >= RAMP_THRESHOLD_MBPS {
            UPLOAD_RAMP_BYTES
        } else {
            UPLOAD_BASE_BYTES
        };
        upload_samples.push(measure_upload(&client, bytes).await?);
        upload_sample_times_ms.push(test_started.elapsed().as_millis() as u64);
        if index + 1 < UPLOAD_SAMPLES {
            tokio::time::sleep(THROUGHPUT_SAMPLE_INTERVAL).await;
        }
    }

    let download_rates: Vec<f64> = download_samples.iter().map(|sample| sample.0).collect();
    let upload_rates: Vec<f64> = upload_samples.iter().map(|sample| sample.0).collect();
    let (download_min_mbps, download_max_mbps) =
        min_max(&download_rates).ok_or("Не удалось измерить загрузку.")?;
    let (upload_min_mbps, upload_max_mbps) =
        min_max(&upload_rates).ok_or("Не удалось измерить отдачу.")?;

    Ok(SpeedTestResult {
        latency_ms: latency_median.round().max(0.0) as u32,
        latency_min_ms: latency_min.round().max(0.0) as u32,
        latency_max_ms: latency_max.round().max(0.0) as u32,
        latency_samples_ms: latency_values,
        latency_sample_times_ms,
        download_mbps: median(download_rates.clone()).ok_or("Не удалось измерить загрузку.")?,
        download_min_mbps,
        download_max_mbps,
        download_spread_pct: spread_percent(&download_rates)
            .ok_or("Не удалось оценить разброс загрузки.")?,
        download_samples_mbps: download_rates,
        download_sample_times_ms,
        upload_mbps: median(upload_rates.clone()).ok_or("Не удалось измерить отдачу.")?,
        upload_min_mbps,
        upload_max_mbps,
        upload_spread_pct: spread_percent(&upload_rates)
            .ok_or("Не удалось оценить разброс отдачи.")?,
        upload_samples_mbps: upload_rates,
        upload_sample_times_ms,
        downloaded_bytes: download_samples.iter().map(|sample| sample.1).sum(),
        uploaded_bytes: upload_samples.iter().map(|sample| sample.1).sum(),
        duration_ms: test_started.elapsed().as_millis() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::{median, min_max, spread_percent};

    #[test]
    fn median_uses_middle_value() {
        assert_eq!(median(vec![9.0, 1.0, 5.0]), Some(5.0));
    }

    #[test]
    fn median_averages_middle_values_for_even_count() {
        assert_eq!(median(vec![8.0, 2.0]), Some(5.0));
    }

    #[test]
    fn reports_min_max_and_full_sample_spread() {
        let values = vec![10.0, 12.0, 11.0];
        assert_eq!(min_max(&values), Some((10.0, 12.0)));
        assert!((spread_percent(&values).unwrap() - 18.181818).abs() < 0.0001);
    }
}
