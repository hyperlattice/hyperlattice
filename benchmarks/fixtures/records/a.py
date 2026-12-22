from subject import select

rows = [{"active": False}, {}, {"active": True}, {"active": True, "x": 1}]
assert select(iter(rows)) == rows
assert select(rows, active=True) == [{"active": True}, {"active": True, "x": 1}]
assert select(rows, active=False) == [{"active": False}, {}]
assert rows == [{"active": False}, {}, {"active": True}, {"active": True, "x": 1}]
