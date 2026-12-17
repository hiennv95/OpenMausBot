; Run after settlement.smt2. Every check must answer unsat, except the one marked "expect sat".
(declare-const pending Bool) (declare-const cancelled Bool) (declare-const is_request Bool)
(declare-const bot Bool) (declare-const turn Bool) (declare-const request Bool) (declare-const text Bool)
(declare-const options Bool) (declare-const permission Bool) (declare-const terminal Bool) (declare-const activity Bool)
(assert (not (and text options)))
(assert (not (and activity (or text options))))
(assert (=> (or text options activity) bot))       ; only the bot writes rows that carry a turn ID
; A terminal reply is never the newest row of a turn being stopped: settlement appends a digest in the
; transaction that marks it. A workspace that breaks this is refused by recovery, not settled.
(assert (=> (and terminal text) (not cancelled)))

(push) (assert (eligible pending cancelled is_request bot turn request text options permission terminal activity))
(assert cancelled)
(assert (not (recoverable pending cancelled is_request bot turn request text options permission terminal activity)))
(echo "every accepted Stop can be recovered after a restart") (check-sat) (pop)
(push) (assert (recoverable pending cancelled is_request bot turn request text options permission terminal activity))
(assert (not (eligible pending cancelled is_request bot turn request text options permission terminal activity)))
(echo "recovery never settles what the live turn could not") (check-sat) (pop)
(push) (assert (not is_request)) (assert (not text)) (assert (not options)) (assert (not activity))
(assert (eligible pending cancelled is_request bot turn request text options permission terminal activity))
(echo "settle once: with a digest or summary as the leaf, nothing is eligible") (check-sat) (pop)
(push) (assert (not pending))
(assert (eligible pending cancelled is_request bot turn request text options permission terminal activity))
(echo "settle once: an answered request is not eligible") (check-sat) (pop)
(push) (assert cancelled) (assert options)
(assert (recoverable pending cancelled is_request bot turn request text options permission terminal activity))
(echo "non-vacuity (expect sat)") (check-sat) (pop)
