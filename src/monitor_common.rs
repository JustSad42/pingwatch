/// "1 Gbps", "2.5 Gbps", "866.7 Mbps" (like Get-NetAdapter's LinkSpeed).
pub fn link_speed(bps: u64) -> String {
    let (v, unit) = if bps >= 1_000_000_000 {
        (bps as f64 / 1e9, "Gbps")
    } else if bps >= 1_000_000 {
        (bps as f64 / 1e6, "Mbps")
    } else if bps >= 1_000 {
        (bps as f64 / 1e3, "Kbps")
    } else {
        (bps as f64, "bps")
    };
    let s = format!("{:.1}", v);
    format!("{} {unit}", s.trim_end_matches(".0"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds() {
        assert_eq!(link_speed(1_000_000_000), "1 Gbps");
        assert_eq!(link_speed(2_500_000_000), "2.5 Gbps");
        assert_eq!(link_speed(866_700_000), "866.7 Mbps");
        assert_eq!(link_speed(100_000_000), "100 Mbps");
    }
}
