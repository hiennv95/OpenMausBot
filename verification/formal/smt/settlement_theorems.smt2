; Run after settlement.smt2. Every check must answer unsat, except the one marked "expect sat".
(declare-const pending Bool) (declare-const cancelled Bool) (declare-const is_request Bool)
(declare-const bot Bool) (declare-const turn Bool) (declare-const request Bool) (declare-const text Bool)
(declare-const options Bool) (declare-const permission Bool) (declare-const terminal Bool)
(assert (not (and text options)))
(assert (=> (or text options) bot))       ; only the bot writes rows that carry a turn ID
(assert (=> terminal (not pending)))      ; settlement marks the reply in the transaction that ends the turn,
(assert (=> (and terminal text) (not cancelled))) ; a failed turn's terminal reply is never stopped later

(push) (assert (eligible pending cancelled is_request bot turn request text options permission terminal))
(assert cancelled)
(assert (not (recoverable pending cancelled is_request bot turn request text options permission terminal)))
(echo "every accepted Stop can be recovered after a restart") (check-sat) (pop)
(push) (assert (recoverable pending cancelled is_request bot turn request text options permission terminal))
(assert (not (eligible pending cancelled is_request bot turn request text options permission terminal)))
(echo "recovery never settles what the live turn could not") (check-sat) (pop)
(push) (assert (not is_request)) (assert (not text)) (assert (not options))
(assert (eligible pending cancelled is_request bot turn request text options permission terminal))
(echo "settle once: with a digest or summary as the leaf, nothing is eligible") (check-sat) (pop)
(push) (assert (not pending))
(assert (eligible pending cancelled is_request bot turn request text options permission terminal))
(echo "settle once: an answered request is not eligible") (check-sat) (pop)
(push) (assert cancelled) (assert options)
(assert (recoverable pending cancelled is_request bot turn request text options permission terminal))
(echo "non-vacuity (expect sat)") (check-sat) (pop)
