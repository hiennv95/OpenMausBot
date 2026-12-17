; Which newest row lets a turn settle. `eligible` is `pending_turn(allow_cancelled = true)` in
; backend/rust/src/workspace/history.rs; `recoverable` is `owned_request` in history/stop.rs.
; pending/cancelled: flags of the request row. The rest describe the active leaf.
(define-fun own ((turn Bool) (request Bool) (text Bool) (options Bool) (permission Bool) (activity Bool)) Bool
  (and turn request (or text activity (and options permission))))
(define-fun eligible ((pending Bool) (cancelled Bool) (is_request Bool) (bot Bool) (turn Bool) (request Bool)
                      (text Bool) (options Bool) (permission Bool) (terminal Bool) (activity Bool)) Bool
  (and pending (or is_request (own turn request text options permission activity))))
(define-fun recoverable ((pending Bool) (cancelled Bool) (is_request Bool) (bot Bool) (turn Bool) (request Bool)
                         (text Bool) (options Bool) (permission Bool) (terminal Bool) (activity Bool)) Bool
  (and pending cancelled
       (or is_request
           (and bot (own turn request text options permission activity) (not (and text terminal))))))
