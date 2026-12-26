;; HTTP/1.1, HTTP/2 and HTTP/3 share the same application handler.
(defun http-parse-length (text limit)
  (let ((size (string-length text)))
    (when (= size 0) (throw 400))
    (when (> size 20) (throw 413))
    (loop [i 0 n 0]
      (if (= i size) n
        (let ((digit (char-at text i)))
          (unless (string-contains? "0123456789" digit) (throw 400))
          (let ((next (+ (* n 10) (string->number digit))))
            (when (> next limit) (throw 413))
            (recur (+ i 1) next)))))))

(defun http-length (text) (http-parse-length text 65536))

(defun http-header-name? (key)
  (let ((size (string-length key)))
    (and (> size 0) (<= size 128)
         (loop [i 0]
           (if (= i size) true
             (if (string-contains? "abcdefghijklmnopqrstuvwxyz0123456789!#$%&'*+-.^_`|~" (char-at key i))
                 (recur (+ i 1))
                 false))))))

;; An invalid field can arrive before the final CRLF. Consume the rest
;; of the bounded header section before closing, without reading the body.
(defun http-reject-headers (client remaining)
  (loop [left remaining]
    (when (= left 0) (throw 400))
    (let ((line (http-read-line client)))
      (if (or (nil? line) (= line ""))
          (throw 400)
          (recur (- left 1))))))

(defun http-read-headers (client)
  (loop [headers (hash-map) remaining 64]
    (let ((line (http-read-line client)))
      (when (nil? line) (throw 400))
      (if (= line "")
          (cond
            ((= (get headers "host" "") "") (throw 400))
            ((contains? headers "expect") (throw 417))
            (true headers))
          (let ((colon (string-index-of line ":")))
            ;; string-index-of returns a byte offset. Accept ASCII headers only.
            (when (or (= remaining 0) (nil? colon) (= colon 0)
                      (/= (string-byte-length line) (string-length line)))
              (http-reject-headers client remaining))
            (let ((key (string-lower (substring line 0 colon)))
                  (value (string-trim (substring line (+ colon 1) (string-length line)))))
              (when (not (http-header-name? key)) (http-reject-headers client remaining))
              (let ((combined
                      (cond
                        ((not (contains? headers key)) value)
                        ((or (= key "sec-websocket-protocol") (= key "sec-websocket-extensions"))
                          (str (get headers key) ", " value))
                        (true (http-reject-headers client remaining)))))
                (when (> (string-byte-length combined) 8192) (http-reject-headers client remaining))
                (recur (assoc headers key combined) (- remaining 1)))))))))

(defun http-framing (method headers limit)
  (if (contains? headers "transfer-encoding")
      (progn
        (when (or (contains? headers "content-length") (= method "GET")
                  (/= (string-lower (get headers "transfer-encoding")) "chunked"))
          (throw 400))
        "chunked")
      (progn
        (when (and (= method "POST") (not (contains? headers "content-length")))
          (throw 411))
        (let ((length (http-parse-length (get headers "content-length" "0") limit)))
          (when (and (= method "GET") (> length 0)) (throw 400))
          length))))

(defun http-read-body (client method headers)
  (let ((size (http-framing method headers 65536)))
    (if (= size "chunked")
        (let ((body (http-read-chunks client)))
          (if (nil? body) (throw 413) body))
        (tcp-read-bytes client size))))

(defun http-request (client path)
  (let ((line (http-read-line client "request")))
    (unless (nil? line)
      (let ((parts (string-split line " ")))
        (unless (= (count parts) 3) (throw 400))
        (let ((method (nth parts 0)) (target (nth parts 1)))
          (unless (and (or (= method "GET") (= method "POST"))
                       (string-starts-with? target "/") (= (nth parts 2) "HTTP/1.1"))
            (throw 400))
          (let ((headers (http-read-headers client)))
            (let ((base (hash-map :method method :target target :headers headers)))
              (if (and (= method "POST") (= (http-settings client path) target))
                  (assoc base :body-stream (http-body-open client (http-framing method headers 1073741824)))
                  (assoc base :body (http-read-body client method headers))))))))))

(defun http-read-request (client) (http-request client ""))

(defun http-chunked-response (status chunks)
  (hash-map :status status :body chunks :chunked true))

(defun http-response (status body)
  (hash-map :status status :body body))

(defun http-json-response (status value)
  (assoc (http-response status (json-stringify value))
         :headers {"Content-Type" "application/json"}))

(defun http-read-json (request)
  (try (json-parse (utf8-decode (get request :body)))
       (catch err (throw :http-invalid-json))))

(defun http-reason (code)
  (get (hash-map 200 "OK" 201 "Created" 202 "Accepted" 204 "No Content"
                 400 "Bad Request" 401 "Unauthorized" 403 "Forbidden" 404 "Not Found"
                 405 "Method Not Allowed" 409 "Conflict" 411 "Length Required"
                 413 "Content Too Large" 415 "Unsupported Media Type" 417 "Expectation Failed"
                 422 "Unprocessable Content" 429 "Too Many Requests"
                 500 "Internal Server Error" 502 "Bad Gateway"
                 503 "Service Unavailable" 504 "Gateway Timeout") code))

(defun http-body? (data)
  (or (string? data)
      (and (vector? data)
           (every (lambda (b) (and (= (type-of b) "integer") (>= b 0) (<= b 255))) data))))

(defun http-status-line (client status)
  (tcp-write-line client (str "HTTP/1.1 " status " " (http-reason status)))
  (let ((alternative (http-alt-svc client)))
    (when alternative (tcp-write-line client (str "Alt-Svc: " alternative)))))

(defun http-response-head (client response default-type)
  ;; Validate all fields before writing the status line.
  (let ((fields (get response :headers {})))
    (let ((text (try (if default-type (http-format-headers fields default-type)
                                      (http-format-headers fields))
                     (catch err (throw 500)))))
      (http-status-line client (get response :status))
      (unless (= text "") (tcp-write client text)))))

(defun http-send-buffered (client response persistent)
  (unless (map? response) (throw 500))
  (let ((status (get response :status)) (body (get response :body))
        (chunked (get response :chunked false)))
    (unless (and (http-reason status)
                 (if chunked (and (vector? body) (every http-body? body)) (http-body? body)))
      (throw 500))
    (http-response-head client response
      (if (if chunked (some (lambda (part) (vector? part)) body) (vector? body))
          "application/octet-stream"
          "text/plain; charset=utf-8"))
    (tcp-write-line client
      (if chunked "Transfer-Encoding: chunked"
          (str "Content-Length: " (if (vector? body) (count body) (string-byte-length body)))))
    (tcp-write-line client (if persistent "Connection: keep-alive" "Connection: close"))
    (tcp-write-line client "")
    (if chunked
        (progn
          (for-each (lambda (part) (unless (empty? part) (http-write-chunk client part))) body)
          (http-write-chunk client ""))
        (if (vector? body) (tcp-write-bytes client body) (tcp-write client body)))))

(defun http-stream-response (status producer)
  (hash-map :status status :producer producer))

(defun http-produce (output producer)
  (producer output)
  (http-stream-write output))

(defun http-send (client response persistent)
  (unless (map? response) (throw 500))
  (let ((producer (get response :producer)) (status (get response :status)))
    (cond
      ((= status 204)
        (unless (http-reason status) (throw 500))
        (http-response-head client response nil)
        (tcp-write-line client (if persistent "Connection: keep-alive" "Connection: close"))
        (tcp-write-line client ""))
      (producer
        (unless (http-reason status) (throw 500))
        (http-response-head client response "application/octet-stream")
        (tcp-write-line client "Transfer-Encoding: chunked")
        (tcp-write-line client (if persistent "Connection: keep-alive" "Connection: close"))
        (tcp-write-line client "")
        ;; No second status line or successful terminator after a failed callback.
        (let ((out (http-stream-open client)))
          (try
            (http-produce out producer)
            (tcp-close out)
            (catch err
              (try (tcp-close out) (catch closed nil))
              (throw "response interrupted")))))
      (true (http-send-buffered client response persistent)))))

(defun http-write-response (client response)
  (http-send client response false))

(defun http-persistent? (headers)
  (let ((tokens (string-split (string-lower (get headers "connection" "")) ",")))
    (not (some (lambda (token) (= (string-trim token) "close")) tokens))))

(defun websocket-response (callback)
  (hash-map :websocket callback))

(defun websocket-stream-response (callback)
  (hash-map :websocket callback :parts true))

(defun websocket-select (request protocols)
  (let ((offers (string-split (get (get request :headers) "sec-websocket-protocol" "") ",")))
    (loop [i 0]
      (when (< i (count protocols))
        (let ((name (nth protocols i)))
          (if (some (lambda (offer) (= name (string-trim offer))) offers)
              name
              (recur (+ i 1))))))))

(defun websocket-deflate (response)
  (assoc response :deflate true))

(defun websocket-protocol (response selected)
  (if selected (assoc response :protocol selected) response))

(defun http-websocket (client key response headers)
  (let ((callback (get response :websocket))
        (ws (websocket-open client key (if (get response :parts) "parts" "messages")
                            (get response :protocol "")
                            (get headers "sec-websocket-protocol" "")
                            (if (get response :deflate) (get headers "sec-websocket-extensions" "") ""))))
    ;; After the handshake, errors must never write an HTTP response.
    (try (callback ws) (catch err nil))
    (try (tcp-close ws) (catch err nil))
    nil))

(defun http-upgrade (client request response)
  (let ((headers (get request :headers)))
    (unless (and (= (get request :method) "GET")
                 (= (string-lower (get headers "upgrade" "")) "websocket")
                 (= (get headers "sec-websocket-version" "") "13")
                 (http-persistent? headers)
                 (some (lambda (token) (= (string-trim token) "upgrade"))
                       (string-split (string-lower (get headers "connection" "")) ",")))
      (throw 400))
    (http-websocket client (get headers "sec-websocket-key" "") response headers)))

;; Keep the scope active through response producers and WebSocket callbacks.
(defun http-invoke (handle handler request)
  (let ((token (http-cancel handle "begin")))
    (let ((response (try
                      (when (http-cancel token "dispatch")
                        (handler (assoc request :cancel-token token)))
                      (catch err
                        (when (= (error-value err) :http-invalid-json)
                          (http-response 400 (http-reason 400)))))))
      (if (http-cancel token "expired")
          (progn
            (http-cancel handle "end")
            (assoc (http-response 504 (http-reason 504)) :expired true))
          response))))

(defun http-dispatch (client handler path)
  (try
    (let ((request (http-request client path)))
      (when request
        (let ((stream (get request :body-stream))
              (response (http-invoke client handler request)))
          (let ((state (if stream (http-body-next stream "status") 200)))
            ;; A response producer may capture the upload handle. Keep it
            ;; alive until the producer finishes, then close the connection
            ;; if input was still pending at the start of the response.
            (let ((defer (and stream (/= state 400) (map? response)
                              (not (get response :websocket)) (get response :producer))))
              (when (and stream (not defer)) (tcp-close stream))
              (cond
                ((and (= state 400) (map? response) (get response :expired)) response)
                ((= state 400) (http-response 400 (http-reason 400)))
                ((not (map? response)) (http-response 500 (http-reason 500)))
                ((get response :websocket) (http-upgrade client request response))
                (true (assoc (assoc response :input (if defer stream nil)) :persistent
                        (and (= state 200) (http-persistent? (get request :headers)))))))))))
    (catch err
      (let ((code (error-value err)))
        (if (http-reason code)
            (http-response code (http-reason code))
            (http-response 400 (http-reason 400)))))))

(defun http-exchange-inner (client handler remaining path)
  (let ((response (http-dispatch client handler path)))
    (when response
      (let ((persistent (and (> remaining 1) (get response :persistent false) (not (http-draining client)))))
        (let ((input (get response :input))
              (result (try (progn (http-send client response persistent) persistent)
                           (catch err
                             (when (= (error-value err) 500)
                               (try (http-write-response client (http-response 500 (http-reason 500)))
                                    (catch failed nil)))
                             false))))
          (when input (try (tcp-close input) (catch closed nil)))
          result)))))

(defun http-exchange (client handler remaining path)
  (let ((result (try (http-exchange-inner client handler remaining path)
                     (catch err false))))
    (http-cancel client "end")
    result))

(defun http2-handle (stream handler)
  (try
    (let ((fields (http2-next stream)))
      (when fields
        (let ((base (hash-map :method (nth fields 0) :target (nth fields 1)
                              :headers (nth fields 2))))
          (let ((response (http-invoke stream handler (if (nil? (nth fields 3))
                                      (assoc base :body-stream stream)
                                      (assoc base :body (nth fields 3))))))
            (unless (map? response) (throw 500))
            (let ((status (get response :status)) (body (get response :body))
                  (headers (get response :headers {}))
                  (callback (get response :websocket)))
              (cond
                (callback (if (= (nth fields 0) "CONNECT")
                              (try (http-websocket stream "" response (nth fields 2))
                                   (catch bad (http2-reply stream 400 ["Bad Request"])))
                              (http2-reply stream 400 ["Bad Request"])))
                ((not (http-reason status)) (throw 500))
                ((= status 204) (http2-reply stream status [] headers))
                ((get response :producer)
                  (progn (http2-reply stream status "stream" headers)
                         (http-produce stream (get response :producer))))
                (true (http2-reply stream status
                        (if (get response :chunked false) body (vector body)) headers))))))))
    (catch err (http2-reply stream 500 ["Internal Server Error"]))))

(defun http2-process (stream handler)
  (try (http2-handle stream handler) (catch err nil))
  (http-cancel stream "end")
  (try (tcp-close stream) (catch closed nil)))

;; A slot stays claimed until the handler returns, including on disconnect.
(defun http2-worker (handler pool)
  (loop [n 0]
    (let ((stream (recv (nth pool 2))))
      (if stream
          (progn
            (http2-process stream handler)
            (http-pool (nth pool 0) "release-stream")
            (recur 0))
          (send (nth pool 3) true)))))

(defun http2-serve (client handler pool)
  (loop [n 0]
    (let ((stream (http2-next client "stream")))
      (when stream
        (if pool
            (let ((grow (http-pool (nth pool 0) "claim-stream")))
              (if (nil? grow)
                  (tcp-close stream)
                  (progn
                    (when (= grow 1) (spawn http2-worker handler pool))
                    (send (nth pool 2) stream))))
            (http2-process stream handler))
        (recur 0)))))

(defun http-client (client handler pool)
  (try
    (if (/= (http-negotiate client "") "http/1.1")
        (http2-serve client handler pool)
        (loop [remaining 100]
          (when (http-exchange client handler remaining "")
            (recur (- remaining 1)))))
    (catch err nil))
  (try (tcp-close client) (catch closed nil)))

(defun http-serve-one (listener handler)
  (http-client (tcp-accept listener) handler nil))

(defun http-worker (handler pool)
  (loop [n 0]
    (let ((client (recv (nth pool 1))))
      (if client
          (progn
            (http-client client handler pool)
            (http-pool (nth pool 0) "release-client")
            (recur 0))
          (send (nth pool 3) true)))))

(defun http-accept (listener handler pool)
  (loop [n 0]
    (unless (nil? (http-pool (nth pool 0) "ready-client"))
      (let ((client (tcp-accept listener)))
        ;; A concurrent update may have lowered the limit during accept.
        (let ((grow (http-pool (nth pool 0) "claim-client")))
          (if (nil? grow)
              (tcp-close client)
              (progn
                (when (= grow 1) (spawn http-worker handler pool))
                (send (nth pool 1) client)
                (recur 0))))))))

(defun http-stop-pool (pool index op)
  (let ((workers (http-pool (nth pool 0) op)))
    (close (nth pool index))
    (dotimes (i workers) (recv (nth pool 3)))))

(defun http-setting (settings key)
  (if (contains? settings key)
      (let ((value (get settings key)))
        (unless (and (= (type-of value) "integer") (> value 0))
          (throw "expected positive integer HTTP setting"))
        value)
      0))

(defun http-validate-timeout (ms)
  (unless (and (= (type-of ms) "integer") (>= ms 0) (<= ms 86400000))
    (throw "expected request timeout from 0 to 86400000 ms"))
  ms)

(defun http-request-timeout (request ms)
  (http-cancel (get request :cancel-token) "timeout" (http-validate-timeout ms)))

(defun http-configure (listener mode options)
  (unless (map? options) (throw "expected HTTP options map"))
  (let ((defaults (hash-map :connections 4 :workers 8 :native-workers 0 :stream-path ""
                            :io-timeout-ms 5000 :handshake-timeout-ms 5000
                            :idle-timeout-ms 10000 :stream-timeout-ms 10000
                            :shutdown-timeout-ms 10000 :request-timeout-ms 0)))
    (unless (every (lambda (key) (contains? defaults key)) (keys options))
      (throw "unknown HTTP option"))
    (let ((settings (if (= mode "start") (merge defaults options) options)))
      (when (and (contains? settings :stream-path) (not (string? (get settings :stream-path))))
        (throw "expected streaming path"))
      (when (contains? settings :request-timeout-ms)
        (http-validate-timeout (get settings :request-timeout-ms)))
      (http-settings listener mode
        (http-setting settings :connections) (http-setting settings :workers)
        (http-setting settings :io-timeout-ms) (http-setting settings :handshake-timeout-ms)
        (http-setting settings :idle-timeout-ms) (http-setting settings :stream-timeout-ms)
        (http-setting settings :shutdown-timeout-ms) (get settings :stream-path 0)
        (get settings :request-timeout-ms -1) (http-setting options :native-workers)))))

(defun http-native-worker-limit ()
  (http-settings "native-workers"))

(defun http-set-native-worker-limit (limit)
  (unless (= (type-of limit) "integer") (throw "expected integer native worker limit"))
  (http-settings "native-workers" limit))

(defun http-reconfigure (listener options)
  (http-configure listener "update" options))

(defun http-cancelled? (request)
  (let ((token (get request :cancel-token)))
    (if token (http-cancel token 0) nil)))

(defun http-check-cancelled (request)
  (when (http-cancelled? request) (throw "HTTP handler cancelled")))

(defun http-cancellable-sleep (request ms)
  (when (http-cancel (get request :cancel-token) ms)
    (throw "HTTP handler cancelled")))

(defun http-run-pool (listener handler pool)
  (let ((failure (try (progn (http-accept listener handler pool) nil)
                      (catch err
                        (let ((failed (try (tcp-close listener) (catch closed false))))
                          (if failed (error-value err) nil))))))
    ;; Connection workers can submit streams until they exit.
    (http-stop-pool pool 1 "join-client")
    (http-stop-pool pool 2 "join-stream")
    (when failure (throw failure))))

(defun http-run (listener handler pool)
  (let ((service (nth pool 0)))
    (try
      (progn (http-cancel service "pool")
             (http-run-pool listener handler pool))
      (catch err
        (http-cancel service "end")
        (http-pool service "finish")
        (throw (error-value err))))
    (http-cancel service "end")
    (http-pool service "finish")
    nil))

(defun http-serve-with (listener handler options)
  (let ((service (http-configure listener "start" options)))
    (http-run listener handler
      (vector service (chan) (chan) (chan)))))

(defun http-serve-stream (listener path handler)
  (http-serve-with listener handler (hash-map :stream-path path)))

(defun http-serve (listener handler) (http-serve-with listener handler (hash-map)))

;; http-fetch leaves response bodies untouched, including binary payloads.
(defun http-get (url options)
  (http-fetch url (assoc options :method "GET")))

(defun http-post (url body options)
  (http-fetch url (assoc (assoc options :method "POST") :body body)))

(defun http-post-json (url value options)
  (let ((headers (get options :headers {})))
    (let ((other (reduce (lambda (m k)
                           (if (and (string? k) (= (string-lower k) "content-type"))
                               (dissoc m k) m))
                         headers (keys headers))))
      (http-post url (json-stringify value)
        (assoc options :headers (assoc other "content-type" "application/json"))))))
