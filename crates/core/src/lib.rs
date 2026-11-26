//! Platform independent snow simulation.

/// The number of fixed simulation steps per second.
pub const STEPS_PER_SECOND: u32 = 120;

#[cfg(test)]
mod tests {
    use super::STEPS_PER_SECOND;

    #[test]
    fn simulation_runs_at_120_hz() {
        assert_eq!(STEPS_PER_SECOND, 120);
    }
}
