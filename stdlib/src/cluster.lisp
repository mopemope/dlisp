(require "http")

;; JSON-RPC 2.0 single calls. Only explicitly supplied handlers are callable.
(defun rpc-id? (id)
  (or (string? id) (= (type-of id) "integer")))

(defun rpc-error (id code message)
  (hash-map "jsonrpc" "2.0" "id" id "error" (hash-map "code" code "message" message)))

(defun rpc-dispatch (methods msg)
  (if (not (and (map? msg) (= (get msg "jsonrpc") "2.0")
                (rpc-id? (get msg "id")) (string? (get msg "method"))))
      (rpc-error nil -32600 "Invalid Request")
      (let* ((id (get msg "id")) (name (get msg "method"))
             (handler (get methods name)) (params (get msg "params" [])))
        (cond
          ((or (not handler) (string-starts-with? name "rpc."))
            (rpc-error id -32601 "Method not found"))
          ((not (or (map? params) (vector? params)))
            (rpc-error id -32602 "Invalid params"))
          (true
            (try (hash-map "jsonrpc" "2.0" "id" id "result" (handler params))
                 (catch e
                   (let ((cause (error-value e)))
                     (if (or (= cause :invalid-service) (= cause :invalid-lease))
                         (rpc-error id -32602 "Invalid params")
                         (rpc-error id -32603 "Internal error"))))))))))

(defun rpc-result (id msg)
  (unless (and (map? msg) (= (get msg "jsonrpc") "2.0")
               (rpc-id? (get msg "id")) (= id (get msg "id"))
               (not (= (contains? msg "result") (contains? msg "error"))))
    (throw :invalid-rpc-response))
  (if (contains? msg "result") (get msg "result")
      (let ((err (get msg "error")))
        (unless (and (map? err) (= (type-of (get err "code")) "integer")
                     (string? (get err "message")))
          (throw :invalid-rpc-response))
        (throw err))))

(defun rpc-call (url id method params options)
  (unless (and (rpc-id? id) (string? method) (or (map? params) (vector? params))
               (map? options) (not (contains? options :method)) (not (contains? options :body)))
    (throw :invalid-rpc-call))
  (let* ((msg (hash-map "jsonrpc" "2.0" "id" id "method" method "params" params))
         (reply (http-post-json url msg options)))
    (unless (= (get reply :status) 200)
      (throw (hash-map :code :rpc-http :status (get reply :status))))
    (rpc-result id (try (json-parse (utf8-decode (get reply :body)))
                        (catch e (throw :invalid-rpc-response))))))

;; Optimistic updates are retried only on a concurrent write.
(defun cluster-update! (cell f)
  (loop [snap (txn-snapshot [cell])]
    (let ((proposal (f (nth (nth snap 1) 0))))
      (if (txn-commit! [cell] (nth snap 0) [(nth proposal 0)])
          (nth proposal 1)
          (recur (txn-snapshot [cell]))))))

(defun service-registry ()
  (atom [0 []]))

(defun service-live (entries)
  (let ((now (monotonic-ms)))
    (filter (lambda (entry) (> (get entry :until) now)) entries)))

(defun service-name? (name)
  (and (string? name) (not (empty? name)) (<= (string-byte-length name) 128)))

(defun service-register! (registry name url ttl)
  (unless (and (service-name? name)
               (string? url) (<= (string-byte-length url) 2048)
               (or (string-starts-with? url "http://") (string-starts-with? url "https://"))
               (= (type-of ttl) "integer") (> ttl 0) (<= ttl 86400000))
    (throw :invalid-service))
  (cluster-update! registry
    (lambda (state)
      (let* ((id (+ 1 (nth state 0)))
             (others (filter (lambda (e) (not (and (= name (get e :name)) (= url (get e :url)))))
                             (service-live (nth state 1))))
             (entry (hash-map :name name :url url :until (deadline-ms ttl) :id id)))
        (when (>= (count others) 256) (throw :registry-full))
        [[id (conj others entry)] id]))))

(defun service-remove! (registry id)
  (unless (= (type-of id) "integer") (throw :invalid-lease))
  (cluster-update! registry
    (lambda (state)
      (let* ((live (service-live (nth state 1)))
             (rest (filter (lambda (e) (/= (get e :id) id)) live)))
        [[(nth state 0) rest] (< (count rest) (count live))]))))

(defun service-discover (registry name)
  (unless (service-name? name) (throw :invalid-service))
  (let ((active (service-live (nth (deref registry) 1))))
    (map (lambda (e) (get e :url)) (filter (lambda (e) (= name (get e :name))) active))))

(defun discovery-methods (registry)
  (hash-map "service.discover"
            (lambda (p) (service-discover registry (get p "name")))
            "service.register"
            (lambda (p) (service-register! registry (get p "name") (get p "url") (get p "ttl-ms")))
            "service.remove"
            (lambda (p) (service-remove! registry (get p "lease")))))

(defun log-json (level event fields)
  (unless (and (string? level) (string? event) (map? fields)) (throw :invalid-log))
  (eprintln (json-stringify (hash-map "time_ms" (unix-ms) "level" level "event" event "fields" fields))))

(defun metrics ()
  (atom {}))

(defun metric-update! (store name kind value)
  (unless (and (string? name) (not (empty? name)) (<= (string-byte-length name) 128)
               (= (type-of value) "integer"))
    (throw :invalid-metric))
  (cluster-update! store
    (lambda (state)
      (let ((old (get state name)))
        (when (and old (/= (get old "type") kind)) (throw :metric-type))
        (when (and (not old) (>= (count state) 256)) (throw :metrics-full))
        (when (and old (= kind "counter") (> value (- 9223372036854775807 (get old "value"))))
          (throw :counter-overflow))
        (let ((next (if (= kind "counter") (+ (if old (get old "value") 0) value) value)))
          [(assoc state name (hash-map "type" kind "value" next)) next])))))

(defun counter-add! (store name delta)
  (unless (and (= (type-of delta) "integer") (>= delta 0)) (throw :invalid-counter))
  (metric-update! store name "counter" delta))

(defun gauge-set! (store name value)
  (metric-update! store name "gauge" value))

(defun cluster-json (status data)
  (hash-map :status status :headers {"Content-Type" "application/json"} :body (json-stringify data)))

(defun health-response (probe)
  (let ((ok (try (= (probe) true) (catch e false))))
    (cluster-json (if ok 200 503) (hash-map "ok" ok))))

(defun rpc-response (methods request)
  (let ((msg (try (vector true (json-parse (utf8-decode (get request :body))))
                  (catch e [false nil]))))
    (if (nth msg 0)
        (let ((reply (rpc-dispatch methods (nth msg 1))))
          (try (cluster-json 200 reply)
               (catch e (cluster-json 200 (rpc-error (get reply "id") -32603 "Internal error")))))
        (cluster-json 200 (rpc-error nil -32700 "Parse error")))))

(defun cluster-handler (methods live ready store)
  (lambda (request)
    (let ((path (get request :target)) (verb (get request :method)))
      (cond
        ((and (= verb "GET") (= path "/live")) (health-response live))
        ((and (= verb "GET") (= path "/ready")) (health-response ready))
        ((and (= verb "GET") (= path "/metrics")) (cluster-json 200 (deref store)))
        ((and (= verb "POST") (= path "/rpc")) (rpc-response methods request))
        (true (cluster-json 404 {"error" "not found"}))))))
