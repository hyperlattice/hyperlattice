from subject import total

assert total([10], discount=15, shipping=8) == 8
assert total([20, 30], discount=15, shipping=8) == 43
