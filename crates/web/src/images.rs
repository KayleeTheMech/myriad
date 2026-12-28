//! The operator's own images from `MYRIAD_IMAGES_DIR`, served at `/images/<name>` for the About page's HTML.

use std::{collections::HashMap, path::Path};

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::state::AppState;

/// Bounds what the images take of the memory of a Pi.
const MAX_IMAGE_BYTES: usize = 1024 * 1024;
const MAX_IMAGES: usize = 32;

/// The images by file name, with their content type.
#[derive(Default)]
pub(crate) struct Images(HashMap<String, (&'static str, Bytes)>);

impl Images {
    /// Reads the image files of `dir` once; other files and folders are left out.
    pub(crate) fn load(dir: &Path) -> Result<Images, String> {
        let failed = |e: std::io::Error| format!("MYRIAD_IMAGES_DIR {}: {e}", dir.display());
        let mut images = HashMap::new();
        for entry in std::fs::read_dir(dir).map_err(failed)? {
            let path = entry.map_err(failed)?.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            let Some(content_type) = content_type(name) else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
            let bytes = std::fs::read(&path).map_err(failed)?;
            if bytes.len() > MAX_IMAGE_BYTES || images.len() == MAX_IMAGES {
                return Err(format!(
                    "MYRIAD_IMAGES_DIR {}: at most {MAX_IMAGES} images of {MAX_IMAGE_BYTES} bytes each",
                    dir.display()
                ));
            }
            images.insert(name.to_owned(), (content_type, Bytes::from(bytes)));
        }
        Ok(Images(images))
    }
}

fn content_type(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

/// Only a name read at startup is found, so a request cannot reach other files.
pub(crate) async fn image(
    State(state): State<AppState>,
    UrlPath(name): UrlPath<String>,
) -> Response {
    match state.images.0.get(&name) {
        Some((content_type, bytes)) => {
            ([(header::CONTENT_TYPE, *content_type)], bytes.clone()).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::Images;

    #[test]
    fn only_the_image_files_of_the_folder_are_loaded() {
        let dir = std::env::temp_dir().join(format!("myriad-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder.png")).unwrap();
        std::fs::write(dir.join("qr.PNG"), b"png").unwrap();
        std::fs::write(dir.join("notes.txt"), b"private").unwrap();
        let images = Images::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(images.0.keys().collect::<Vec<_>>(), ["qr.PNG"]);
        assert_eq!(images.0["qr.PNG"].0, "image/png");
        assert!(Images::load(&dir).is_err());
    }
}
