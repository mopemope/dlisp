(require "db")
(require "supervisor")

;; Run one job. A process that exits before ack leaves the lease recoverable.
;; Use :id as an idempotency key for any real external side effect.
(defun handle-next (db)
  (let ((job (queue-claim! db 30000)))
    (if job
        (progn
          (print [(get job :id) (get job :payload) (get job :attempt)])
          (unless (queue-ack! db job) (throw :lease-lost)))
        (print :idle))))

(defun main ()
  (let ((args (script-args)))
    (unless (or (= (count args) 1) (= (count args) 3))
      (throw "usage: durable_worker.lisp DB [ID MESSAGE]"))
    (with-db (db (first args))
      (queue-init! db)
      (if (= (count args) 3)
          (print (enqueue! db (nth args 1) (nth args 2)))
          (await (supervise {:name :worker :max-restarts 2} handle-next db))))))
