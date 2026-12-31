# SPEC-001 แกนบัญชีคู่และเงิน

เกณฑ์รับงานของสิ่งที่ใช้อยู่จริง เขียนย้อนหลัง 2026-12-31 จาก `PRODUCT.md` และการทดสอบที่มี ไม่ได้เพิ่มความต้องการใหม่

ไลบรารี Rust ไม่ต่อฐานข้อมูลใด

## เกณฑ์รับงาน (acceptance criteria)

| ข้อ | ต้องเป็นจริง | พิสูจน์ด้วย |
|---|---|---|
| AC-01 | เงินไม่ผ่านเลขทศนิยมของเครื่อง | `src/lib.rs`: "parses_fixed_point_money_without_float_rounding" |
| AC-02 | คนละสกุลเงินคำนวณรวมกันไม่ได้ | `src/lib.rs`: "prevents_cross_currency_arithmetic" |
| AC-03 | รายการที่ไม่สมดุลถูกปฏิเสธ | `src/lib.rs`: "rejects_unbalanced_entries" |
| AC-04 | ลงรายการเดิมซ้ำไม่เกิดผลซ้ำ | `src/lib.rs`: "enforces_idempotent_transaction_posting" |
| AC-05 | แบ่งเงินแล้วรวมกลับเท่าเดิม | `src/lib.rs`: "allocates_with_largest_remainder_and_exact_sum" |
| AC-06 | งบทดลองสมดุล | `tests/accounting_test.rs`: "trial_balance_balances_and_shows_each_side" |
| AC-07 | สินทรัพย์เท่ากับหนี้สินบวกทุน | `tests/accounting_test.rs`: "balance_sheet_equation_holds" |
| AC-08 | ปิดงวดแล้วแก้งวดนั้นไม่ได้ | `tests/accounting_test.rs`: "close_moves_earnings_to_retained_and_locks_the_period" |
| AC-09 | ปิดสวิตช์ไว้ก่อนเสมอถ้าไม่ได้เปิด | `src/command.rs`: "feature_flag_fails_closed" |

## นอกขอบเขต

การเก็บข้อมูล และการยื่นภาษี
