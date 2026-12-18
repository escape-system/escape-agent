use axum::Json;
use axum::extract::rejection::JsonRejection;
use escape_types::ApiError;
use serde_json::{Map, Value};

use crate::data::schema_error;
use crate::error::ErrorResponse;

/// `POST /api/experimental/generate` and `/generate/text`
pub(super) async fn generate_text(payload: Result<Json<Value>, JsonRejection>) -> ErrorResponse {
    unavailable_generation(
        payload,
        validate_text_body,
        "text generation service not attached",
    )
}

/// `POST /api/experimental/generate/image`
pub(super) async fn generate_image(payload: Result<Json<Value>, JsonRejection>) -> ErrorResponse {
    unavailable_generation(
        payload,
        validate_image_body,
        "image generation service not attached",
    )
}

/// `POST /api/experimental/generate/decisions`
pub(super) async fn generate_decisions(
    payload: Result<Json<Value>, JsonRejection>,
) -> ErrorResponse {
    unavailable_generation(
        payload,
        validate_decisions_body,
        "decision generation service not attached",
    )
}

/// `POST /api/session/{sid}/generate`
pub(super) async fn generate_session_text(
    payload: Result<Json<Value>, JsonRejection>,
) -> ErrorResponse {
    unavailable_generation(
        payload,
        validate_session_body,
        "session text generation service not attached",
    )
}

/// Validate the documented body and then report the missing generator. Schema
/// errors win over the `503`, so malformed requests are never reported as a
/// transient unavailability.
fn unavailable_generation(
    payload: Result<Json<Value>, JsonRejection>,
    validate: fn(&Value) -> Result<(), String>,
    message: &'static str,
) -> ErrorResponse {
    let Json(value) = match payload {
        Ok(payload) => payload,
        Err(rejection) => return ErrorResponse::from(schema_error(rejection)),
    };
    match validate(&value) {
        Ok(()) => ErrorResponse::from(ApiError::service_unavailable(message)),
        Err(error) => ErrorResponse::from(schema_error(error)),
    }
}

/// The request body must be a JSON object.
fn body_object(value: &Value) -> Result<&Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| "the request body must be a JSON object".to_owned())
}

/// A required string field.
fn string_field<'a>(object: &'a Map<String, Value>, name: &str) -> Result<&'a str, String> {
    object
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("`{name}` must be a string"))
}

/// `Model.Ref` requires `id` and `providerID`; `variant` is an optional string.
fn validate_model(value: &Value) -> Result<(), String> {
    let model = value
        .as_object()
        .ok_or_else(|| "`model` must be an object".to_owned())?;
    string_field(model, "id")?;
    string_field(model, "providerID")?;
    if let Some(variant) = model.get("variant")
        && !variant.is_string()
    {
        return Err("`model.variant` must be a string".to_owned());
    }
    Ok(())
}

fn validate_optional_model(object: &Map<String, Value>) -> Result<(), String> {
    match object.get("model") {
        None | Some(Value::Null) => Ok(()),
        Some(model) => validate_model(model),
    }
}

fn validate_text_body(value: &Value) -> Result<(), String> {
    let object = body_object(value)?;
    string_field(object, "prompt")?;
    validate_optional_model(object)
}

fn validate_image_body(value: &Value) -> Result<(), String> {
    let object = body_object(value)?;
    let model = object
        .get("model")
        .ok_or_else(|| "`model` is required".to_owned())?;
    validate_model(model)?;
    string_field(object, "prompt")?;
    if let Some(images) = object.get("images")
        && !images.is_array()
    {
        return Err("`images` must be an array".to_owned());
    }
    if let Some(n) = object.get("n")
        && n.as_u64().is_none_or(|n| n == 0)
    {
        return Err("`n` must be a positive integer".to_owned());
    }
    if let Some(aspect) = object.get("aspect")
        && !aspect.is_string()
    {
        return Err("`aspect` must be a string".to_owned());
    }
    if let Some(resolution) = object.get("resolution")
        && !resolution.is_string()
    {
        return Err("`resolution` must be a string".to_owned());
    }
    Ok(())
}

fn validate_decisions_body(value: &Value) -> Result<(), String> {
    let object = body_object(value)?;
    let model = object
        .get("model")
        .ok_or_else(|| "`model` is required".to_owned())?;
    validate_model(model)?;
    let input = object
        .get("input")
        .ok_or_else(|| "`input` is required".to_owned())?;
    if !input.is_array() {
        return Err("`input` must be an array".to_owned());
    }
    let questions = object
        .get("questions")
        .ok_or_else(|| "`questions` is required".to_owned())?;
    let Some(questions) = questions.as_array() else {
        return Err("`questions` must be an array".to_owned());
    };
    if questions.is_empty() {
        return Err("at least one decision question is required".to_owned());
    }
    if questions.iter().any(|question| !question.is_object()) {
        return Err("each decision question must be an object".to_owned());
    }
    Ok(())
}

fn validate_session_body(value: &Value) -> Result<(), String> {
    let object = body_object(value)?;
    string_field(object, "prompt")?;
    Ok(())
}
