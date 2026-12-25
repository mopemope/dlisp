;; A deliberately small HTTP/1.1 subset, one request per connection.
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

(defun http-read-headers (client)
  (loop [headers (hash-map) remaining 64]
    (let ((line (tcp-read-line client)))
      (when (nil? line) (throw 400))
      (if (= line "")
          (if (= (get headers "host" "") "") (throw 400) headers)
          (let ((colon (string-index-of line ":")))
            ;; string-index-of returns a byte offset. Accept ASCII headers only.
            (when (or (= remaining 0) (nil? colon) (= colon 0)
                      (/= (string-byte-length line) (string-length line)))
              (throw 400))
            (let ((key (string-lower (substring line 0 colon)))
                  (value (string-trim (substring line (+ colon 1) (string-length line)))))
              (when (or (contains? headers key) (not (http-header-name? key))
                        (= key "transfer-encoding"))
                (throw 400))
              (when (= key "expect") (throw 417))
              (recur (assoc headers key value) (- remaining 1))))))))

(defun http-read-request (client)
  (let ((line (tcp-read-line client)))
    (when (nil? line) (throw 400))
    (let ((parts (string-split line " ")))
      (unless (= (count parts) 3) (throw 400))
      (let ((method (nth parts 0)) (target (nth parts 1)))
        (unless (and (or (= method "GET") (= method "POST"))
                     (string-starts-with? target "/") (= (nth parts 2) "HTTP/1.1"))
          (throw 400))
        (let ((headers (http-read-headers client)))
          (when (and (= method "POST") (not (contains? headers "content-length")))
            (throw 411))
          (let ((length (http-length (get headers "content-length" "0"))))
            (when (and (= method "GET") (> length 0)) (throw 400))
            (hash-map :method method :target target :headers headers
                      :body (tcp-read-bytes client length))))))))

(defun http-response (status body)
  (hash-map :status status :body body))

(defun http-reason (code)
  (get (hash-map 200 "OK" 201 "Created" 400 "Bad Request" 404 "Not Found"
                 411 "Length Required" 413 "Content Too Large" 417 "Expectation Failed"
                 500 "Internal Server Error") code))

(defun http-write-response (client response)
  (unless (map? response) (throw 500))
  (let ((status (get response :status)) (body (get response :body)))
    (unless (and (http-reason status)
                 (or (string? body)
                     (and (vector? body)
                          (every (lambda (b) (and (= (type-of b) "integer") (>= b 0) (<= b 255))) body))))
      (throw 500))
    (tcp-write-line client (str "HTTP/1.1 " status " " (http-reason status)))
    (tcp-write-line client (if (vector? body) "Content-Type: application/octet-stream"
                               "Content-Type: text/plain; charset=utf-8"))
    (tcp-write-line client (str "Content-Length: " (if (vector? body) (count body) (string-byte-length body))))
    (tcp-write-line client "Connection: close")
    (tcp-write-line client "")
    (if (vector? body) (tcp-write-bytes client body) (tcp-write client body))))

(defun http-dispatch (client handler)
  (try
    (let ((request (http-read-request client)))
      (try (handler request) (catch err (http-response 500 (http-reason 500)))))
    (catch err
      (let ((code (error-value err)))
        (if (http-reason code)
            (http-response code (http-reason code))
            (http-response 400 (http-reason 400)))))))

(defun http-serve-one (listener handler)
  (let ((client (tcp-accept listener)))
    ;; Only validation throws 500, before sending the status line.
    (try
      (try (http-write-response client (http-dispatch client handler))
        (catch err
          (when (= (error-value err) 500)
            (http-write-response client (http-response 500 (http-reason 500))))))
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
