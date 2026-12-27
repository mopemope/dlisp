;; One supervisor per child. A restart never races a still-running attempt.
(defun supervisor-function? (x)
  (or (= (type-of x) "function") (= (type-of x) "closure")))

(defun supervisor-range? (n lo hi)
  (and (= (type-of n) "integer") (>= n lo) (<= n hi)))

(defun supervisor-settings (options f)
  (let ((defaults {:restart :transient :max-restarts 3 :window-ms 60000
                   :delay-ms 10 :max-delay-ms 1000 :timeout-ms nil
                   :events nil :name nil}))
    (unless (and (map? options) (supervisor-function? f)
                 (every (lambda (k) (contains? defaults k)) (keys options)))
      (throw "invalid supervisor options or function"))
    (let* ((cfg (merge defaults options)) (policy (get cfg :restart))
           (events (get cfg :events)) (timeout (get cfg :timeout-ms))
           (name (get cfg :name)))
      (unless (and (or (= policy :permanent) (= policy :transient) (= policy :temporary))
                   (supervisor-range? (get cfg :max-restarts) 0 1000)
                   (supervisor-range? (get cfg :window-ms) 1 86400000)
                   (supervisor-range? (get cfg :delay-ms) 0 86400000)
                   (supervisor-range? (get cfg :max-delay-ms) (get cfg :delay-ms) 86400000)
                   (or (nil? timeout) (supervisor-range? timeout 1 86400000))
                   (or (nil? events) (channel? events))
                   (or (nil? name) (string? name) (keyword? name)))
        (throw "invalid supervisor setting"))
      cfg)))

(defun supervisor-event (cfg event attempt status)
  (let ((events (get cfg :events)))
    (when events
      (try-send events (hash-map :event event :name (get cfg :name)
                                 :attempt attempt :status status :at (unix-ms))))))

(defun supervisor-attempt (cfg f args attempt)
  (let* ((timeout (get cfg :timeout-ms))
         (child (if timeout (apply task-timeout timeout f args) (apply task f args))))
    (try (progn (supervisor-event cfg :started attempt :running) (join child))
         (catch e
           (cancel child)
           (join child)
           (throw (error-value e))))))

(defun supervisor-unwrap (result)
  (let ((status (nth result 0)) (value (nth result 1)))
    (cond ((= status :ok) value)
          ((= status :error) (throw value))
          (true (throw :child-cancelled)))))

(defun supervisor-loop (cfg f args)
  (let ((policy (get cfg :restart)) (limit (get cfg :max-restarts))
        (window (get cfg :window-ms)) (base (get cfg :delay-ms)))
    (loop [attempt 1 history [] delay base]
      (let* ((result (supervisor-attempt cfg f args attempt))
             (status (nth result 0))
             (now (monotonic-ms))
             (recent (filter (lambda (at) (< (- now at) window)) history)))
        (supervisor-event cfg :exited attempt status)
        (cond
          ((or (= policy :temporary) (and (= policy :transient) (= status :ok)))
            (supervisor-unwrap result))
          ((>= (count recent) limit)
            (supervisor-event cfg :exhausted attempt status)
            (throw (hash-map :code :restart-limit :name (get cfg :name)
                             :attempt attempt :last result)))
          (true
            (let ((wait (if (empty? recent) base delay)))
              (supervisor-event cfg :restarting attempt status)
              (sleep wait)
              (recur (+ attempt 1) (conj recent now)
                     (min (get cfg :max-delay-ms) (* 2 wait))))))))))

(defun supervise (options f &rest args)
  (task supervisor-loop (supervisor-settings options f) f args))

;; Each named entry is [options function arg ...]. Stop siblings on a setup
;; failure, but an individual child's runtime failure stays isolated.
;; Explicit callback bodies let the JIT see that task operations cannot
;; throw the input group back to the caller.
(defun supervisor-stop (group)
  (for-each (lambda (job) (cancel job)) (vals group))
  (map-vals (lambda (job) (join job)) group))

(defun supervisor-status (group)
  (map-vals (lambda (job) (task-status job)) group))

(defun supervisor-start (specs)
  (unless (and (map? specs) (not (empty? specs))) (throw "expected named child specifications"))
  ;; Validate the whole specification before any worker can run.
  (for-each
    (lambda (name)
      (let ((spec (get specs name)))
        (unless (and (vector? spec) (>= (count spec) 2) (map? (nth spec 0)))
          (throw "expected [options function args...]"))
        (supervisor-settings (assoc (nth spec 0) :name name) (nth spec 1))))
    (keys specs))
  ;; The synchronous callback shares a local binding with the cleanup
  ;; handler. No task reads or updates the group while it is being built.
  (let ((group {}))
    (try
      (progn
        (for-each
          (lambda (name)
            (let* ((spec (get specs name))
                   (job (apply supervise (assoc (nth spec 0) :name name) (drop 1 spec))))
              (setq group (assoc group name job))))
          (keys specs))
        group)
      (catch e
        (supervisor-stop group)
        (throw (error-value e))))))

;; Callers opt in to retrying a particular error. Never replay a write merely
;; because a timeout left its outcome unknown.
(defun retry (options f &rest args)
  (let ((defaults {:max-attempts 3 :delay-ms 10 :max-delay-ms 1000 :retry? nil}))
    (unless (and (map? options) (supervisor-function? f)
                 (every (lambda (k) (contains? defaults k)) (keys options)))
      (throw "invalid retry options or function"))
    (let* ((cfg (merge defaults options)) (limit (get cfg :max-attempts))
           (base (get cfg :delay-ms)) (cap (get cfg :max-delay-ms))
           (again (get cfg :retry?)))
      (unless (and (supervisor-function? again)
                   (supervisor-range? limit 1 1000)
                   (supervisor-range? base 0 86400000)
                   (supervisor-range? cap base 86400000))
        (throw "retry requires :retry? and valid limits"))
      (loop [attempt 1 delay base]
        (let ((result (try [true (apply f args)] (catch e [false (error-value e)]))))
          (cond ((nth result 0) (nth result 1))
                ((or (>= attempt limit) (not (again (nth result 1)))) (throw (nth result 1)))
                (true (sleep delay) (recur (+ attempt 1) (min cap (* 2 delay))))))))))
