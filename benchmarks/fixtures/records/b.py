from subject import select

rows = [{"id": 2}, {"id": 1}]
assert select(iter(rows)) == rows
assert select(rows, limit=0) == []
assert select(rows, limit=1) == [{"id": 2}]
assert select(rows, limit=10) == rows
assert rows == [{"id": 2}, {"id": 1}]
try:
    select([], limit=-1)
except ValueError:
    pass
else:
    raise AssertionError("negative limit")
