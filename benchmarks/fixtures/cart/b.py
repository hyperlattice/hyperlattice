from subject import total

assert total([10, 20]) == 30
assert total([10, 20], shipping=8) == 38
assert total([], shipping=5) == 5
try:
    total([1], shipping=-1)
except ValueError:
    pass
else:
    raise AssertionError("negative shipping")
