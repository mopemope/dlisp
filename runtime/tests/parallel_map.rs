use dlisp_runtime::jobs::parallel::Group;
use std::sync::Barrier;

#[test]
fn competing_maps_reserve_all_slots_or_none() {
    // Two batches fit individually, but not together. Keep the winning
    // batch alive until both attempts have finished, without using sleeps.
    let barrier = Barrier::new(2);
    let compete = || {
        barrier.wait();
        let batch = Group::reserve(200, 200);
        barrier.wait();
        usize::from(batch.is_ok())
    };
    std::thread::scope(|s| {
        let other = s.spawn(compete);
        assert_eq!(compete() + other.join().unwrap(), 1);
    });
    assert!(Group::reserve(256, 256).is_ok());
}
