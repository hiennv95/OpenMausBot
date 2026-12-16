; `validate_parent` in backend/rust/src/workspace_lease.rs: does a child accept the root record as its parent's?
(define-fun accepted ((linux Bool) (ppid Bool) (pid Bool) (token Bool) (mo Bool) (ml Bool) (meq Bool)
                      (bo Bool) (bl Bool) (beq Bool) (heq Bool) (nso Bool) (nsl Bool) (nseq Bool)
                      (so Bool) (sn Bool) (seq Bool)) Bool
  (and ppid pid token
       (not (and mo ml (not meq)))
       (not (and bo bl (not beq)))
       (or (and bo bl beq) (and (not linux) mo ml meq) heq)
       (not (and linux (or (not nso) (not (and nsl nseq)))))
       (not (and linux so (not (and sn seq))))))
