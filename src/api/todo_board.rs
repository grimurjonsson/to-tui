//! The todo board: today's todos for a project drawn as a kanban board, one
//! column per todo state and one swimlane per top-level todo. It is a view over
//! the same `/api/todos` data the Tasks page edits, so it needs no storage of
//! its own; these handlers only serve the static page.

use axum::{http::header, response::IntoResponse};

pub async fn page() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../../web/todo-board.html"))
}

pub async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript")],
        include_str!("../../web/todo-board.js"),
    )
}

pub async fn style() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css")],
        include_str!("../../web/todo-board.css"),
    )
}
