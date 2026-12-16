//! Decode the original JSON token once. Parsing a REAL as f64 first can
//! round twice. Parsing large integer counts as f64 loses low bits.
use super::NorthboundCtx;
use ia2_engine::{monitor::MAX_JSON_INTEGER, DebugValue, Scalar};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

#[derive(Deserialize)]
struct Request<'a> {
    name: String,
    #[serde(borrow)]
    value: &'a RawValue,
    // Omitted is the legacy, unscoped form. Explicit null is invalid.
    #[serde(default, deserialize_with = "run_id")]
    run_id: Option<String>,
}

fn run_id<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn decode(ty: Scalar, token: &RawValue) -> Result<DebugValue, String> {
    let raw = token.get();
    if raw.starts_with('"') {
        let literal: String = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        return literal.parse::<DebugValue>().map_err(|e| e.to_string());
    }
    if ty == Scalar::Bool && !matches!(raw, "true" | "false" | "0" | "1") {
        return Err("expected a boolean or 0/1".into());
    }
    if ty.width() == 64 && !ty.is_float() && !ty.is_text() {
        let n = raw
            .parse::<i64>()
            .ok()
            .filter(|n| n.unsigned_abs() <= MAX_JSON_INTEGER)
            .ok_or_else(|| {
                format!(
                    "expected a safe JSON integer or a typed {} literal",
                    ty.name()
                )
            })?;
        if matches!(
            ty,
            Scalar::Time | Scalar::Ltime | Scalar::Date | Scalar::Dt | Scalar::Tod
        ) {
            let literal = ty
                .typed_text(n as u64)
                .ok_or_else(|| format!("invalid {} value", ty.name()))?;
            return DebugValue::engineering(ty, &literal);
        }
    }
    DebugValue::engineering(ty, raw)
}

pub(super) fn refuse(ctx: &NorthboundCtx, name: &str, why: &str) {
    let result = format!("rejected: {why}");
    crate::commands::record_audit(&ctx.audit, "mqtt", "write", name, None, None, &result);
    tracing::warn!(name, %result, "northbound write rejected");
}

/// Broker replay and queue overflow must be visible even when no
/// operation reaches the scan. Retain a name if one was supplied.
pub(super) fn refused_packet(ctx: &NorthboundCtx, payload: &[u8], why: &str) {
    let request = serde_json::from_slice::<Request<'_>>(payload).ok();
    refuse(
        ctx,
        request.as_ref().map_or("", |req| req.name.as_str()),
        why,
    );
}

pub(super) async fn handle_write(ctx: &NorthboundCtx, payload: &[u8]) {
    let req = match serde_json::from_slice::<Request<'_>>(payload) {
        Ok(req) => req,
        Err(_) => return refuse(ctx, "", "invalid MQTT write payload"),
    };
    if req
        .run_id
        .as_deref()
        .is_some_and(|v| v != ctx.handle.run_id())
    {
        return refuse(ctx, &req.name, "run_id does not match this runtime");
    }
    let ty = match ctx.handle.variable_type(&req.name) {
        Ok(ty) => ty,
        Err(e) => return refuse(ctx, &req.name, &e.to_string()),
    };
    let value = match decode(ty, req.value) {
        Ok(value) => value,
        Err(why) => return refuse(ctx, &req.name, &why),
    };
    let result = ctx.handle.write_variable(&req.name, value).await;
    let (applied, outcome) = crate::commands::write_audit_outcome(value, &result);
    crate::commands::record_audit(
        &ctx.audit,
        "mqtt",
        "write",
        &req.name,
        Some(value),
        applied,
        &outcome,
    );
    match result {
        Ok(_) => tracing::info!(name = %req.name, %value, %outcome, "northbound write applied"),
        Err(e) => tracing::warn!(name = %req.name, %e, "northbound write failed"),
    }
}
