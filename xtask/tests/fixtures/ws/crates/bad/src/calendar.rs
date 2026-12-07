pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    (1970 + days / 365, 1, 1)
}

pub fn days_since(days: i64) -> i64 {
    days
}
