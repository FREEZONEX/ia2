use ia2_engine::Scalar;
use project::NumericValue as Number;

pub(super) fn numeric_value(var: &serde_json::Value) -> Option<Number> {
    let ty = var.get("type_name")?.as_str()?;
    if let Some(bits) = var.get("bits") {
        let raw = bits.as_u64().or_else(|| bits.as_i64().map(|v| v as u64))?;
        return ia2_engine::monitor::numeric_reading(Scalar::from_name(ty)?, raw)
            .filter(|v| v.is_finite());
    }
    // Legacy display-only data. Never use it to reinterpret raw bits.
    let display = var.get("value")?.as_str()?;
    if ty.eq_ignore_ascii_case("BOOL") {
        return match display.to_ascii_uppercase().as_str() {
            "TRUE" => Some(Number::from(1_i64)),
            "FALSE" => Some(Number::ZERO),
            _ => None,
        };
    }
    display
        .strip_prefix("16#")
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .map(Number::from)
}
