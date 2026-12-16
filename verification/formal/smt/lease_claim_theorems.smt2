; Run after lease_claim.smt2. Every check must answer unsat, except the ones marked "expect sat".
(declare-const linux Bool) (declare-const mo Bool) (declare-const ml Bool) (declare-const meq Bool)
(declare-const bo Bool) (declare-const bl Bool) (declare-const beq Bool) (declare-const heq Bool)
(declare-const nso Bool) (declare-const nsl Bool) (declare-const nseq Bool) (declare-const esrch Bool)
(declare-const so Bool) (declare-const sn Bool) (declare-const seq Bool)
; The world the record describes.
(declare-const alive Bool) (declare-const same_machine Bool) (declare-const same_boot Bool) (declare-const same_ns Bool)
(assert (=> (and mo ml) (= meq same_machine)))              ; machine ids are unique (no cloned VMs)
(assert (=> (and bo bl) (= beq same_boot)))                 ; boot ids are unique
(assert (=> same_boot same_machine))
(assert (=> (and linux nso nsl same_boot) (= nseq same_ns)))
(assert (=> (and alive same_machine) same_boot))            ; a running process belongs to the running boot
(assert (=> (and alive same_boot (or (not linux) same_ns)) (not esrch)))
(assert (=> (and alive same_boot same_ns so sn) seq))       ; start ticks do not change

(push) (assert (dead linux mo ml meq bo bl beq heq nso nsl nseq esrch so sn seq)) (assert alive)
(echo "safety: a live owner is never retired") (check-sat) (pop)
(push) (assert (dead linux mo ml meq bo bl beq heq nso nsl nseq esrch so sn seq))
(echo "non-vacuity (expect sat)") (check-sat) (pop)
(push)
(assert (and mo ml meq bo bl beq same_boot (=> linux (and nso nsl nseq)) esrch))
(assert (not (dead linux mo ml meq bo bl beq heq nso nsl nseq esrch so sn seq)))
(echo "liveness: an exited owner of this boot is retired") (check-sat) (pop)
