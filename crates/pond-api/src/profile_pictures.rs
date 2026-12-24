//! A member's profile picture. Any paired screen in the home draws it; the member and the owner
//! change it. What is sent is cut to a square and encoded again, so the Pond keeps one small JPEG
//! and nothing else the file carried, such as where a photo was taken.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, DefaultBodyLimit, Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Extension, Json, Router,
};
use base64::Engine as _;
use image::{imageops::FilterType, DynamicImage, ImageDecoder, ImageReader};
use pond_core::models::domain::image_limits::MAX_IMAGE_BYTES;
use pond_core::security::ports::policy::Principal;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::image_normalize::{decode_limits, TRANSCODE_JPEG_QUALITY};
use crate::me::{caller_member, failure, server_error, Failure};
use crate::AppState;

/// The square kept: three times the largest circle a screen draws, for a dense display.
const EDGE_PX: u32 = 512;

const BODY_LIMIT: usize = MAX_IMAGE_BYTES * 4 / 3 + 1024;

pub(crate) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/profiles/{id}/picture",
        get(picture)
            .put(set_picture)
            .delete(remove_picture)
            .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

/// The version of each member's picture. A list of people is drawn without pictures rather than
/// refused when these cannot be read.
pub(crate) async fn versions(state: &AppState) -> HashMap<String, String> {
    state
        .profile_repo
        .picture_versions()
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "profile pictures unreadable; people are listed without them");
            HashMap::new()
        })
}

/// The member's own device, or the owner's.
async fn may_change(
    state: &Arc<AppState>,
    principal: Option<&Extension<Principal>>,
    id: &str,
) -> Result<(), Failure> {
    if caller_member(state, principal)
        .await
        .is_ok_and(|member| member == id)
    {
        return Ok(());
    }
    crate::routes::require_household_role_manager(state, principal).await
}

/// `GET /api/v1/profiles/{id}/picture`: the JPEG, or `404` for a member without one.
async fn picture(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Response, Failure> {
    let picture = state
        .profile_repo
        .picture(&id)
        .await
        .map_err(server_error)?
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "this person has no picture"))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg".to_string()),
            // Screens ask with the version in the query, so an address never changes its bytes.
            (
                header::CACHE_CONTROL,
                "private, max-age=2592000, immutable".to_string(),
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        picture,
    )
        .into_response())
}

#[derive(Deserialize)]
struct NewPicture {
    /// A JPEG, PNG or WebP, in base64.
    image: String,
}

/// `PUT /api/v1/profiles/{id}/picture`
async fn set_picture(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
    body: Result<Json<NewPicture>, JsonRejection>,
) -> Result<Json<Value>, Failure> {
    may_change(&state, principal.as_ref(), &id).await?;
    let Json(sent) = body.map_err(|rejection| match rejection.status() {
        StatusCode::PAYLOAD_TOO_LARGE => failure(
            StatusCode::PAYLOAD_TOO_LARGE,
            "that picture is over 4 MB: send a smaller one",
        ),
        _ => failure(StatusCode::BAD_REQUEST, rejection.body_text()),
    })?;
    crate::routes::require_profile_exists(&state, &id).await?;
    let unreadable = || {
        failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "that picture could not be read: send a JPEG, PNG or WebP",
        )
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(sent.image.trim())
        .map_err(|_| unreadable())?;
    // A decoder's panic on a damaged file is a file that could not be read.
    let jpeg = tokio::task::spawn_blocking(move || square_jpeg(&bytes))
        .await
        .ok()
        .flatten()
        .ok_or_else(unreadable)?;
    let version = crate::captures::hash_of(&jpeg);
    state
        .profile_repo
        .set_picture(&id, &jpeg, &version)
        .await
        .map_err(server_error)?;
    tracing::info!(profile = %id, bytes = jpeg.len(), "profile picture set");
    Ok(Json(json!({ "picture": version })))
}

/// `DELETE /api/v1/profiles/{id}/picture`: back to the letter. Removing none is not an error.
async fn remove_picture(
    State(state): State<Arc<AppState>>,
    principal: Option<Extension<Principal>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, Failure> {
    may_change(&state, principal.as_ref(), &id).await?;
    state
        .profile_repo
        .remove_picture(&id)
        .await
        .map_err(server_error)?;
    tracing::info!(profile = %id, "profile picture removed");
    Ok(Json(json!({ "picture": null })))
}

/// The middle of the picture as an upright [`EDGE_PX`] square; `None` when it cannot be read.
fn square_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = decode_limits();
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // `from_decoder` does not hold the decoded picture to the limit, as `ImageReader::decode` does.
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    // A phone stores a turned photo with a note to turn it back, and the note is not kept.
    let turned = decoder.orientation().ok()?;
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(turned);
    // Cut before it is scaled: scaling a strip 1 px wide to fill the square takes gigabytes.
    let side = picture.width().min(picture.height());
    let (left, top) = ((picture.width() - side) / 2, (picture.height() - side) / 2);
    let square = picture.crop_imm(left, top, side, side).resize_exact(
        EDGE_PX,
        EDGE_PX,
        FilterType::Triangle,
    );
    // Transparent edges on white, not the black a plain conversion leaves.
    let mut canvas = image::RgbaImage::from_pixel(EDGE_PX, EDGE_PX, image::Rgba([255; 4]));
    image::imageops::overlay(&mut canvas, &square.into_rgba8(), 0, 0);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, TRANSCODE_JPEG_QUALITY)
        .encode_image(&DynamicImage::ImageRgba8(canvas).into_rgb8())
        .ok()?;
    Some(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, paint: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        let picture = image::RgbaImage::from_fn(width, height, |x, y| image::Rgba(paint(x, y)));
        let mut out = Cursor::new(Vec::new());
        picture.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn a_picture_becomes_its_middle_square() {
        // Red sides, a blue middle as wide as the picture is tall.
        let wide = png(300, 100, |x, _| match x {
            100..200 => [0, 0, 255, 255],
            _ => [255, 0, 0, 255],
        });
        let square = image::load_from_memory(&square_jpeg(&wide).unwrap())
            .unwrap()
            .into_rgb8();
        assert_eq!(square.dimensions(), (EDGE_PX, EDGE_PX));
        for at in [(20, 20), (256, 256), (490, 490)] {
            let [red, _, blue] = square.get_pixel(at.0, at.1).0;
            assert!(blue > 200 && red < 60, "{at:?} is {red},{blue}");
        }
    }

    #[test]
    fn see_through_edges_are_white() {
        let clear = png(64, 64, |_, _| [0, 0, 0, 0]);
        let square = image::load_from_memory(&square_jpeg(&clear).unwrap()).unwrap();
        assert!(square
            .into_rgb8()
            .get_pixel(5, 5)
            .0
            .iter()
            .all(|c| *c > 250));
    }

    #[test]
    fn a_strip_one_pixel_wide_is_cut_before_it_is_scaled() {
        let strip = png(1, 4096, |_, _| [10, 200, 10, 255]);
        let square = image::load_from_memory(&square_jpeg(&strip).unwrap()).unwrap();
        assert_eq!((square.width(), square.height()), (EDGE_PX, EDGE_PX));
    }

    #[test]
    fn a_picture_over_the_decode_limit_is_refused() {
        // Small as a file, 128 MiB decoded.
        let mut deep = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba16(image::ImageBuffer::new(4096, 4096))
            .write_to(&mut deep, image::ImageFormat::Png)
            .unwrap();
        assert!(deep.get_ref().len() < MAX_IMAGE_BYTES);
        assert!(square_jpeg(deep.get_ref()).is_none());
    }

    #[test]
    fn what_is_not_a_picture_is_refused() {
        assert!(square_jpeg(b"<svg onload=alert(1)>").is_none());
        assert!(square_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3]).is_none());
        assert!(square_jpeg(&[]).is_none());
    }
}
