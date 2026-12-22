from subject import select

rows = [{}, {"active": True, "x": 2}, {"active": True, "x": 1}]
assert select(iter(rows), active=True, limit=1) == [{"active": True, "x": 2}]
assert select(rows, active=False, limit=1) == [{}]
