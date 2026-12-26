use super::run_case_in_modes;

const MODES: &[&str] = &["interpreter", "checked-jit", "aot", "aot-release"];

#[test]
fn bounded_fifo_distinguishes_nil_full_closed_and_timeout() {
    run_case_in_modes(
        "(let ((ch (chan 2)))
           (print [(chan-count ch) (send ch nil) (try-send ch 7) (chan-count ch)])
           (print [(try-send ch 8) (send-timeout ch 9 2) (chan-count ch)])
           (print [(recv-timeout ch 0) (send-timeout ch 10 0)])
           (close ch)
           (print [(send ch 11) (try-send ch 12) (send-timeout ch 13 1)])
           (print [(try-recv ch) (recv-timeout ch 0) (recv-timeout ch 0) (chan-count ch)]))
         (print (recv-timeout (chan) 2))",
        concat!(
            "[0 true :sent 2]\n[:full :timeout 2]\n[[:value nil] :sent]\n",
            "[false :closed :closed]\n[7 [:value 10] [:closed nil] 0]\n[:timeout nil]\n"
        ),
        0,
        MODES,
    );
}

#[test]
fn select_receives_once_in_vector_order_and_preserves_closed_messages() {
    run_case_in_modes(
        "(let ((a (chan 1)) (b (chan)))
           (print (select [a b] 2))
           (send b nil)
           (send a 42)
           (close b)
           (print (select [a b] 0))
           (print (select [a b] 0))
           (print (select [a b] 0))
           (print [(chan-count a) (chan-count b)]))",
        "[:timeout nil nil]\n[:value 0 42]\n[:value 1 nil]\n[:closed 1 nil]\n[0 0]\n",
        0,
        MODES,
    );
}

#[test]
fn invalid_arguments_do_not_consume_or_enqueue_values() {
    run_case_in_modes(
        "(print [(try (send 1 2) (catch e :bad)) (try (recv 1) (catch e :bad))
                  (try (try-recv 1) (catch e :bad)) (try (close 1) (catch e :bad))])
         (print (try (chan 0) (catch e :capacity)))
         (print (try (chan 1.5) (catch e :fraction)))
         (print (try (select [] 0) (catch e :empty)))
         (let ((ch (chan 2)))
           (send ch 42)
           (print (try (select [ch 1] 0) (catch e :channel)))
           (print (try (recv-timeout ch -1) (catch e :negative)))
           (print (try (send-timeout ch 9 nil) (catch e :timeout)))
           (print [(try-recv ch) (chan-count ch)]))",
        "[:bad :bad :bad :bad]\n:capacity\n:fraction\n:empty\n:channel\n:negative\n:timeout\n[42 0]\n",
        0,
        MODES,
    );
}

#[test]
fn blocked_senders_resume_on_receive_or_close_and_select_observes_delayed_send() {
    run_case_in_modes(
        "(let ((a (chan 1)) (b (chan)) (done (chan)))
           (send a 1)
           (spawn (lambda () (sleep 10) (send b (recv a))))
           (print (send a [2 :payload nil]))
           (print (select [b done] 3000))
           (spawn (lambda () (sleep 10) (close a)))
           (print (send a 3))
           (print (recv a))
           (spawn (lambda () (sleep 10) (send done nil)))
           (print (recv-timeout done 3000)))",
        "true\n[:value 0 1]\nfalse\n[2 :payload nil]\n[:value nil]\n",
        0,
        &["interpreter", "jit", "aot", "aot-release"],
    );
}

#[test]
fn task_deadlines_interrupt_channel_waits_without_late_delivery() {
    run_case_in_modes(
        "(let ((full (chan 1)) (empty (chan)))
           (send full 42)
           (print (join (task-timeout 20 send full 2)))
           (print (join (task-timeout 20 send-timeout full 3 30000)))
           (print (join (task-timeout 20 recv-timeout empty 30000)))
           (print (join (task-timeout 20 select [empty] 30000)))
           (print [(recv full) (chan-count full) (chan-count empty)]))",
        concat!(
            "[:cancelled nil]\n[:cancelled nil]\n",
            "[:cancelled nil]\n[:cancelled nil]\n[42 0 0]\n"
        ),
        0,
        MODES,
    );
}
