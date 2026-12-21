from subject import total

assert total([10, 20]) == 30
assert total([10, 20], discount=8) == 22
assert total([3], discount=5) == 0
try:
    total([], discount=-1)
except ValueError:
    pass
else:
    raise AssertionError("negative discount")
