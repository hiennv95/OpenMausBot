; `Record::prove_dead` in backend/rust/src/workspace_lease.rs: may a claimant retire this owner record?
; mo/ml: owner/local record carries a machine id, meq: the ids are equal (bo/bl/beq boot, nso/nsl/nseq pid namespace).
(define-fun conflict ((mo Bool) (ml Bool) (meq Bool)) Bool (and mo ml (not meq)))
(define-fun dead ((linux Bool) (mo Bool) (ml Bool) (meq Bool) (bo Bool) (bl Bool) (beq Bool) (heq Bool)
                  (nso Bool) (nsl Bool) (nseq Bool) (esrch Bool) (so Bool) (sn Bool) (seq Bool)) Bool
  (and (not (conflict mo ml meq))
       (or (and mo ml meq bo bl (not beq) (or (not linux) heq))
           (and bo bl beq
                (not (and linux (or (not nso) (not (and nsl nseq)))))
                (or esrch (and linux so sn (not seq)))))))
