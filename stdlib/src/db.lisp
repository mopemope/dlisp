;; Pass the handle as an argument so the cleanup bindings stay hygienic.
(defun call-with-db (path body)
  (let* ((db (db-open path))
         (result (try (body db)
                      (catch e (try (db-close db) (catch closed nil)) (throw (error-value e))))))
    (db-close db)
    result))

(defmacro with-db (binding &rest body)
  (if (and (list? binding) (= (count binding) 2) (symbol? (first binding)))
      `(call-with-db ,(nth binding 1) (lambda (,(first binding)) ,@body))
      (throw "with-db requires (name path)")))

(defun db-query-one (db sql params)
  (let ((rows (db-query db sql params)))
    (cond ((empty? rows) nil)
          ((= (count rows) 1) (nth rows 0))
          (true (throw "db-query-one: multiple rows")))))

;; Leased jobs survive process exit. Keep completed IDs to deduplicate
;; redelivery. The attempt number fences off a late response from an old owner.
(defun queue-init! (db)
  (db-transaction db
    [["CREATE TABLE IF NOT EXISTS dlisp_jobs (seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, payload TEXT NOT NULL, attempt INTEGER NOT NULL DEFAULT 0, available INTEGER NOT NULL DEFAULT 0, done INTEGER NOT NULL DEFAULT 0, leased INTEGER NOT NULL DEFAULT 0)" []]
     ["CREATE INDEX IF NOT EXISTS dlisp_jobs_ready ON dlisp_jobs(done, available, seq)" []]])
  true)

(defun enqueue! (db id payload)
  (unless (and (string? id) (not (empty? id))) (throw "enqueue! requires a non-empty string ID"))
  ;; Leave room for row metadata and all RETURNING column names.
  (let ((encoded (json-stringify payload)))
    (when (> (+ (string-byte-length id) (string-byte-length encoded)) 1048448)
      (throw "queue: payload too large"))
    (= 1 (db-execute db "INSERT INTO dlisp_jobs(id,payload) VALUES (?,?) ON CONFLICT(id) DO NOTHING"
                     [id encoded]))))

(defun queue-claim! (db lease-ms)
  (unless (and (= (type-of lease-ms) "integer") (> lease-ms 0) (<= lease-ms 86400000))
    (throw "queue-claim! requires a lease of 1..86400000 ms"))
  (let ((rows (nth (db-transaction db
    [["UPDATE dlisp_jobs SET leased=1, attempt=attempt+1, available=CAST(unixepoch('subsec')*1000 AS INTEGER)+? WHERE seq=(SELECT seq FROM dlisp_jobs WHERE done=0 AND available<=CAST(unixepoch('subsec')*1000 AS INTEGER) ORDER BY seq LIMIT 1) RETURNING id,payload,attempt,available" [lease-ms]]]) 0)))
    (if (empty? rows) nil
        (let ((row (nth rows 0)))
          (hash-map :id (get row "id") :payload (json-parse (get row "payload"))
                    :attempt (get row "attempt") :lease-until (get row "available"))))))

(defun queue-finish! (db job done delay-ms)
  (unless (and (map? job) (string? (get job :id))
               (= (type-of (get job :attempt)) "integer") (> (get job :attempt) 0)
               (= (type-of delay-ms) "integer") (>= delay-ms 0) (<= delay-ms 86400000))
    (throw "invalid queue job or delay"))
  (= 1 (db-execute db "UPDATE dlisp_jobs SET done=?,leased=0,available=CAST(unixepoch('subsec')*1000 AS INTEGER)+? WHERE id=? AND attempt=? AND done=0 AND leased=1 AND available>CAST(unixepoch('subsec')*1000 AS INTEGER)"
                   [done delay-ms (get job :id) (get job :attempt)])))

(defun queue-ack! (db job)
  (queue-finish! db job true 0))

(defun queue-nack! (db job delay-ms)
  (queue-finish! db job false delay-ms))
