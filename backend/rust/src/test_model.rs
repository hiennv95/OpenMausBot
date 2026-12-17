//! Seeded sequence generation and shrinking shared by the state-machine model tests.

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

pub fn sequences(default: u64) -> u64 {
    std::env::var("OMB_MODEL_SEQUENCES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// Run `count` random sequences; on failure, delete operations while the failure persists.
pub fn check<Op: Clone + std::fmt::Debug>(
    count: u64,
    length: usize,
    generate: impl Fn(&mut Rng) -> Op,
    run: impl Fn(&[Op]) -> Result<(), String>,
) {
    for seed in 0..count {
        let mut rng = Rng::new(seed + 1);
        let mut ops: Vec<Op> = (0..1 + rng.below(length))
            .map(|_| generate(&mut rng))
            .collect();
        let Err(mut failure) = run(&ops) else {
            continue;
        };
        let mut index = 0;
        while index < ops.len() {
            let mut shorter = ops.clone();
            shorter.remove(index);
            match run(&shorter) {
                Err(still) => (ops, failure, index) = (shorter, still, 0),
                Ok(()) => index += 1,
            }
        }
        panic!("seed {seed}: {failure}\nshrunk sequence: {ops:#?}");
    }
}
