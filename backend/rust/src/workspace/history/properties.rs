use super::*;
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 100,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn concurrent_reads_wait_their_turn_and_only_the_overflow_is_refused(
        running in 1usize..4,
        waiting in 1usize..12,
        requests in 1usize..24,
    ) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
            .unwrap();
        let served = runtime.block_on(async {
            let slots = ReadSlots::new(running, waiting);
            let reads: Vec<_> = (0..requests)
                .map(|_| {
                    let slots = slots.clone();
                    tokio::spawn(async move {
                        let permit = slots.acquire().await?;
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        drop(permit);
                        Some(())
                    })
                })
                .collect();
            let mut served = 0;
            for read in reads {
                served += usize::from(read.await.unwrap().is_some());
            }
            served
        });
        prop_assert_eq!(served, requests.min(running + waiting));
    }
}
