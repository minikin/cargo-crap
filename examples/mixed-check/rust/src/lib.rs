/// Shipping cost in cents for a parcel.
pub fn shipping_cents(grams: u32, express: bool) -> u32 {
    let base = if grams > 1000 { 900 } else { 500 };
    if express { base * 2 } else { base }
}

#[cfg(test)]
mod tests {
    use super::shipping_cents;

    #[test]
    fn heavy_and_express_parcels_cost_more() {
        assert_eq!(shipping_cents(200, false), 500);
        assert_eq!(shipping_cents(2000, true), 1800);
    }
}
