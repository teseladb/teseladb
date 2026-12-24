# deadlock-soft with advisory locks: d2 waits for e1 (soft edge), e1 waits for d1 (hard edge), d1 waits for e2 (soft
# edge), e2 waits for d2 (hard edge). d1 goes before e2.

session d1
setup { BEGIN; SET deadlock_timeout = '10s'; }
step d1a1 { SELECT pg_advisory_xact_lock_shared(1); }
step d1a2 { SELECT pg_advisory_xact_lock_shared(2); }
step d1c { COMMIT; }

session d2
setup { BEGIN; SET deadlock_timeout = '10ms'; }
step d2a2 { SELECT pg_advisory_xact_lock_shared(2); }
step d2a1 { SELECT pg_advisory_xact_lock_shared(1); }
step d2c { COMMIT; }

session e1
setup { BEGIN; SET deadlock_timeout = '10s'; }
step e1l { SELECT pg_advisory_xact_lock(1); }
step e1c { COMMIT; }

session e2
setup { BEGIN; SET deadlock_timeout = '10s'; }
step e2l { SELECT pg_advisory_xact_lock(2); }
step e2c { COMMIT; }

permutation d1a1 d2a2 e1l e2l d1a2 d2a1 d1c e1c d2c e2c
permutation d1a1 e1l d2a1 d1c e1c d2c e2c
permutation d1a1 d2a1 e1l d1a1 d1c d2c e1c e2c
