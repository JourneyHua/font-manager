use crate::trust;
use anyhow::{Context, Result, ensure};
use reqwest::blocking::{Client, Response};
use std::{
    io::Read,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(crate) fn client() -> Result<Client> {
    Client::builder()
        .user_agent("FontManager/0.1 (official catalog; MIT)")
        .https_only(true)
        // No redirect is accepted, even to another official file or revision.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(120))
        .build()
        .context("cannot initialize HTTPS client")
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "operation cancelled");
    Ok(())
}

pub(crate) fn response(
    client: &Client,
    url: &str,
    cancel: &AtomicBool,
    maximum: u64,
) -> Result<Response> {
    check_cancel(cancel)?;
    let target = trust::validate_request_url(url)?;
    let response = client
        .get(target.clone())
        .send()
        .with_context(|| format!("official request failed: {target}"))?;
    check_cancel(cancel)?;
    ensure!(
        !response.status().is_redirection(),
        "official endpoint redirect refused"
    );
    ensure!(
        response.url() == &target,
        "official request changed its URL"
    );
    let response = response.error_for_status()?;
    ensure!(
        response.content_length().is_none_or(|n| n <= maximum),
        "official response exceeds size limit"
    );
    Ok(response)
}

pub(crate) fn bytes(
    client: &Client,
    url: &str,
    cancel: &AtomicBool,
    maximum: u64,
) -> Result<Vec<u8>> {
    let mut response = response(client, url, cancel, maximum)?;
    let expected = response.content_length();
    let mut output = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        check_cancel(cancel)?;
        let n = response
            .read(&mut chunk)
            .context("official response interrupted")?;
        if n == 0 {
            break;
        }
        ensure!(
            output.len() as u64 + n as u64 <= maximum,
            "official response exceeds size limit"
        );
        output.extend_from_slice(&chunk[..n]);
    }
    check_cancel(cancel)?;
    ensure!(
        expected.is_none_or(|n| n == output.len() as u64),
        "official response was truncated"
    );
    Ok(output)
}
