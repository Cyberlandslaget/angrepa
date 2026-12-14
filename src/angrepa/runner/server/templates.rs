use axum::{
    body::Bytes,
    extract::Path,
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};

// GET /templates/
async fn list() -> (StatusCode, Json<Value>) {
    let dir = match std::fs::read_dir(TEMPLATE_DIR) {
        Ok(dir) => dir,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({"status": "error", "message": format!("Failed to read template dir: {:?}", e)}).into(),
            );
        }
    };

    (
        StatusCode::OK,
        json!({"status": "ok", "templates": dir
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect::<Vec<_>>()})
        .into(),
    )
}

/// Directory holding the exploit templates
const TEMPLATE_DIR: &str = "./data/templates";

/// Returns true if `name` is a plain directory name, i.e. it cannot escape
/// [`TEMPLATE_DIR`] (no `..`, separators, absolute paths, etc.)
fn is_safe_template_name(name: &str) -> bool {
    let mut components = std::path::Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) && !name.contains(['/', '\\'])
}

// GET /templates/:template
async fn download(Path(template): Path<String>) -> Response {
    // the path is percent-decoded, so e.g. `..%2F..%2Fetc` arrives as `../../etc`
    if !is_safe_template_name(&template) {
        return (StatusCode::BAD_REQUEST, "Invalid template name").into_response();
    }

    let dir = std::path::Path::new(TEMPLATE_DIR).join(&template);
    if !dir.is_dir() {
        return (StatusCode::NOT_FOUND, "Template not found").into_response();
    }

    let mut tar = tar::Builder::new(Vec::new());
    let bytes = match tar
        .append_dir_all(".", &dir)
        .and_then(|()| tar.into_inner())
    {
        Ok(bytes) => Bytes::from(bytes),
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to pack template: {e}"),
            )
                .into_response()
        }
    };

    (
        [
            (header::CONTENT_TYPE, "application/x-tar".to_string()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{template}.tar\""),
            ),
        ],
        bytes,
    )
        .into_response()
}

// /templates/
pub fn router() -> Router {
    Router::new()
        .route("/", get(list))
        .route("/:template", get(download))
}

#[cfg(test)]
mod tests {
    use super::is_safe_template_name;

    #[test]
    fn accepts_plain_names() {
        for name in ["python", "py_java", "python_fakeflags", "a.b"] {
            assert!(is_safe_template_name(name), "{name}");
        }
    }

    #[test]
    fn rejects_traversal() {
        for name in [
            "",
            ".",
            "..",
            "../..",
            "../../etc",
            "/etc",
            "a/b",
            "a/../..",
            "..\\..",
        ] {
            assert!(!is_safe_template_name(name), "{name:?}");
        }
    }
}
