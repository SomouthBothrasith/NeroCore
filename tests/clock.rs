use std::time::Duration;

#[derive(Default)]
pub struct ManualClock(Duration);

impl ManualClock {
    pub fn advance(&mut self, delta: Duration) {
        self.0 = self
            .0
            .checked_add(delta)
            .expect("script exceeds clock range");
    }

    pub fn now(&self) -> Duration {
        self.0
    }
}
