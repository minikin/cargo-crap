/// Shipping cost in cents for a parcel.
pub fn shipping_cents(grams: u32, express: bool) -> u32 {
    let base = if grams > 1000 { 900 } else { 500 };
    if express { base * 2 } else { base }
}

#[cfg(test)]
mod tests {
    use super::shipping_cents;

    #[test]
    fn the_crate_builds_and_runs() {
        let _ = shipping_cents;
    }
}
