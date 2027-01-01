
fn normalize_reason(reason: &str, action: ObserverAction) -> Result<String, VerdictError> {
    let trimmed = reason.trim();
    if action != ObserverAction::None && trimmed.is_empty() {
        return Err(VerdictError::MissingField("reason"));
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    let mut out = if words.len() > MAX_REASON_WORDS {
        format!("{}…", words[..MAX_REASON_WORDS].join(" "))
    } else {
        trimmed.to_owned()
    };
    if out.chars().count() > MAX_REASON_CHARS {
        out = truncate_chars(&out, MAX_REASON_CHARS);
    }
    Ok(out)
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, VerdictError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(VerdictError::InvalidJson(
            "expected a string field".to_owned(),
        )),
    }
}

fn string_array(value: &Value, field: &'static str) -> Result<Vec<String>, VerdictError> {
    let array = value.as_array().ok_or(VerdictError::InvalidJson(format!(
        "{field} must be an array"
    )))?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        let text = item
            .as_str()
            .ok_or_else(|| VerdictError::InvalidJson(format!("{field} must contain strings")))?;
        if !text.is_empty() {
            out.push(text.to_owned());
        }
    }
    Ok(out)
}
