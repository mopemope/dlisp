;; HTTP/1.1 and HTTP/2 share the same application handler.
(defun http-length (text)
  (let ((size (string-length text)))
    (when (= size 0) (throw 400))
    (when (> size 20) (throw 413))
    (loop [i 0 n 0]
      (if (= i size) n
        (let ((digit (char-at text i)))
          (unless (string-contains? "0123456789" digit) (throw 400))
          (let ((next (+ (* n 10) (string->number digit))))
            (when (> next 65536) (throw 413))
            (recur (+ i 1) next)))))))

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
              (when (or (contains? headers key) (not (http-header-name? key)))
                (http-reject-headers client remaining))
              (recur (assoc headers key value) (- remaining 1))))))))

(defun http-read-body (client method headers)
  (if (contains? headers "transfer-encoding")
      (progn
        (when (or (contains? headers "content-length") (= method "GET")
                  (/= (string-lower (get headers "transfer-encoding")) "chunked"))
          (throw 400))
        (let ((body (http-read-chunks client)))
          (if (nil? body) (throw 413) body)))
      (progn
        (when (and (= method "POST") (not (contains? headers "content-length")))
          (throw 411))
        (let ((length (http-length (get headers "content-length" "0"))))
          (when (and (= method "GET") (> length 0)) (throw 400))
          (tcp-read-bytes client length)))))

(defun http-read-request (client)
  (let ((line (http-read-line client)))
    (unless (nil? line)
      (let ((parts (string-split line " ")))
        (unless (= (count parts) 3) (throw 400))
        (let ((method (nth parts 0)) (target (nth parts 1)))
          (unless (and (or (= method "GET") (= method "POST"))
                       (string-starts-with? target "/") (= (nth parts 2) "HTTP/1.1"))
            (throw 400))
          (let ((headers (http-read-headers client)))
            (hash-map :method method :target target :headers headers
                      :body (http-read-body client method headers))))))))

(defun http-chunked-response (status chunks)
  (hash-map :status status :body chunks :chunked true))

(defun http-response (status body)
  (hash-map :status status :body body))

(defun http-reason (code)
  (get (hash-map 200 "OK" 201 "Created" 400 "Bad Request" 404 "Not Found"
                 411 "Length Required" 413 "Content Too Large" 417 "Expectation Failed"
                 500 "Internal Server Error") code))

(defun http-body? (data)
  (or (string? data)
      (and (vector? data)
           (every (lambda (b) (and (= (type-of b) "integer") (>= b 0) (<= b 255))) data))))

(defun http-send (client response persistent)
  (unless (map? response) (throw 500))
  (let ((status (get response :status)) (body (get response :body))
        (chunked (get response :chunked false)))
    (unless (and (http-reason status)
                 (if chunked (and (vector? body) (every http-body? body)) (http-body? body)))
      (throw 500))
    (tcp-write-line client (str "HTTP/1.1 " status " " (http-reason status)))
    (tcp-write-line client
      (if (if chunked (some (lambda (part) (vector? part)) body) (vector? body))
          "Content-Type: application/octet-stream"
          "Content-Type: text/plain; charset=utf-8"))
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

(defun http-write-response (client response)
  (http-send client response false))

(defun http-persistent? (headers)
  (let ((tokens (string-split (string-lower (get headers "connection" "")) ",")))
    (not (some (lambda (token) (= (string-trim token) "close")) tokens))))

(defun http-dispatch (client handler)
  (try
    (let ((request (http-read-request client)))
      (when request
        (try
          (let ((response (handler request)))
            (unless (map? response) (throw 500))
            (assoc response :persistent (http-persistent? (get request :headers))))
          (catch err (http-response 500 (http-reason 500))))))
    (catch err
      (let ((code (error-value err)))
        (if (http-reason code)
            (http-response code (http-reason code))
            (http-response 400 (http-reason 400)))))))

(defun http-exchange (client handler remaining)
  (let ((response (http-dispatch client handler)))
    (when response
      (let ((persistent (and (> remaining 1) (get response :persistent false))))
        (try
          (http-send client response persistent)
          persistent
          (catch err
            ;; Validation fails before any status line is written.
            (when (= (error-value err) 500)
              (http-write-response client (http-response 500 (http-reason 500))))
            false))))))

;; The driver delivers complete requests in readiness order. HTTP/2
;; transports response parts as DATA, never HTTP/1.1 chunk framing.
(defun http2-serve (client handler)
  (loop [n 0]
    (let ((fields (http2-next client)))
      (when fields
        (try
          (let ((request (hash-map :method (nth fields 0) :target (nth fields 1)
                                   :headers (nth fields 2) :body (nth fields 3))))
            (let ((response (handler request)))
              (unless (map? response) (throw 500))
              (let ((status (get response :status)) (body (get response :body)))
                (unless (http-reason status) (throw 500))
                (http2-reply client status (if (get response :chunked false) body (vector body))))))
          (catch err (http2-reply client 500 ["Internal Server Error"])))
        (recur (+ n 1))))))

(defun http-serve-one (listener handler)
  (let ((client (tcp-accept listener)))
    (try
      (if (= (http-negotiate client) "h2")
          (http2-serve client handler)
          (loop [remaining 100]
            (when (http-exchange client handler remaining)
              (recur (- remaining 1)))))
      (catch err nil))
    (tcp-close client)))

(defun http-worker (listener handler done)
  (try
    (loop [n 0]
      (http-serve-one listener handler)
      (recur 0))
    (catch err
      ;; One worker closes a failed listener. A listener already closed
      ;; by a handler or another worker is a normal stop signal.
      (let ((failed (try (tcp-close listener) (catch closed false))))
        (send done (if failed (error-value err) nil))))))

(defun http-serve (listener handler)
  (tcp-local-addr listener)
  (let ((done (chan)))
    (dotimes (i 4) (spawn http-worker listener handler done))
    (loop [remaining 4 failure nil]
      (if (= remaining 0)
          (when failure (throw failure))
          (let ((result (recv done)))
            (recur (- remaining 1) (if (nil? result) failure result)))))))
