RESULT: fail exit 101
FAILURES: 2
1. ERROR: test_divide (test_calc.TestCalc.test_divide) | /work/calc/test_calc.py:14
   Traceback (most recent call last):
     File "/work/calc/test_calc.py", line 14, in test_divide
   …
       return a / b
              ~~^~~
   ZeroDivisionError: division by zero
2. FAIL: test_subtract (test_calc.TestCalc.test_subtract) | /work/calc/test_calc.py:10
   Traceback (most recent call last):
     File "/work/calc/test_calc.py", line 10, in test_subtract
       self.assertEqual(subtract(3, 1), 3)
   AssertionError: 2 != 3
