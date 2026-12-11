//! Hand the preview's original image to Oculante. @req DECL0005

use anyhow::{Context, Result, anyhow, bail, ensure};
use blitz_traits::net::Request;
use dioxus::prelude::try_consume_context;
use std::{io::Write, path::Path, process::Stdio, sync::Arc};
use tempfile::NamedTempFile;
use url::Url;

pub(crate) async fn open(source: Url) -> Result<()> {
    let download;
    let path = match source.scheme() {
        "file" => source
            .to_file_path()
            .map_err(|()| anyhow!("Invalid local image path"))?,
        "http" | "https" => {
            download = download_image(source).await?;
            download.path().to_owned()
        }
        _ => bail!("Unsupported image URL scheme"),
    };
    let metadata = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("Read {}", path.display()))?;
    ensure!(metadata.is_file(), "{} is not a file", path.display());

    // Oculante reopens the file while viewing it, so retain downloads until it exits.
    let status = tokio::process::Command::new("oculante")
        .arg("--")
        .arg(&path)
        .stdin(Stdio::null())
        .status()
        .await
        .context("Start oculante from PATH")?;
    ensure!(status.success(), "Oculante exited with {status}");
    Ok(())
}

async fn download_image(source: Url) -> Result<NamedTempFile> {
    let provider =
        try_consume_context::<Arc<blitz_net::Provider>>().context("Image network unavailable")?;
    let (resolved, bytes) = provider
        .fetch_async(Request::get(source))
        .await
        .map_err(|error| anyhow!("Fetch image: {error}"))?;
    tokio::task::spawn_blocking(move || save_download(&resolved, &bytes))
        .await
        .context("Image file worker")?
}

fn save_download(resolved: &str, bytes: &[u8]) -> Result<NamedTempFile> {
    let format = image::guess_format(bytes).ok();
    let url = Url::parse(resolved).context("Resolve downloaded image URL")?;
    let extension = format
        .as_ref()
        .and_then(|format| format.extensions_str().first().copied())
        .or_else(|| {
            blitz_dom::node::SvgImageData::from_data(bytes, &Default::default())
                .is_ok()
                .then_some("svg")
        })
        .or_else(|| {
            Path::new(url.path())
                .extension()
                .and_then(|extension| extension.to_str())
                .filter(|extension| {
                    extension.len() <= 16
                        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
                })
        });
    let suffix = extension.map_or_else(String::new, |extension| format!(".{extension}"));
    let mut file = tempfile::Builder::new()
        .prefix("roxidian-image-")
        .suffix(&suffix)
        .tempfile()
        .context("Create temporary image")?;
    file.write_all(bytes).context("Write temporary image")?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensionless_gif_download_keeps_all_frames() -> Result<()> {
        use image::{Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};
        use std::{ffi::OsStr, fs};

        let frames = [Rgba([255, 0, 0, 255]), Rgba([0, 255, 0, 255])]
            .map(|pixel| Frame::new(RgbaImage::from_pixel(1, 1, pixel)));
        let mut bytes = Vec::new();
        GifEncoder::new(&mut bytes).encode_frames(frames)?;

        let download = save_download("https://example.com/image?id=1", &bytes)?;
        assert_eq!(download.path().extension(), Some(OsStr::new("gif")));
        assert_eq!(fs::read(download.path())?, bytes);
        let path = download.path().to_owned();
        drop(download);
        assert!(!path.exists());
        Ok(())
    }
}
