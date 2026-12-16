; Run after lease_delegation.smt2. "writer_is_parent": the live parent process wrote the record.
(declare-const linux Bool) (declare-const ppid Bool) (declare-const pid Bool) (declare-const token Bool)
(declare-const mo Bool) (declare-const ml Bool) (declare-const meq Bool) (declare-const bo Bool)
(declare-const bl Bool) (declare-const beq Bool) (declare-const heq Bool) (declare-const nso Bool)
(declare-const nsl Bool) (declare-const nseq Bool) (declare-const so Bool) (declare-const sn Bool)
(declare-const seq Bool) (declare-const writer_is_parent Bool)
(assert (=> (and linux so sn) (= seq writer_is_parent)))    ; start ticks identify one incarnation of a pid

(push) (assert (accepted linux ppid pid token mo ml meq bo bl beq heq nso nsl nseq so sn seq))
(assert (not (and ppid pid token)))
(echo "only the capability of the recorded direct parent is accepted") (check-sat) (pop)
(push) (assert linux) (assert so) (assert (accepted linux ppid pid token mo ml meq bo bl beq heq nso nsl nseq so sn seq))
(assert (not writer_is_parent))
(echo "linux: a dead predecessor's record is refused") (check-sat) (pop)
(push) (assert (not linux)) (assert (accepted linux ppid pid token mo ml meq bo bl beq heq nso nsl nseq so sn seq))
(assert (not writer_is_parent))
(echo "macos: a dead predecessor's record is refused (expect sat: known limit)") (check-sat)
(get-value (ppid pid token writer_is_parent)) (pop)
