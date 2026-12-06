import unittest

import pytest

"""
def test_in_docstring():
    pass
"""


def test_top_level():
    assert True


@pytest.mark.parametrize("x", [1, 2])
async def test_async(x):
    pass


def helper_test():
    pass


class TestGroup:
    def test_in_class(self):
        def test_nested_function():
            pass

    def not_a_test(self):
        pass

    class TestInner:
        def test_inner(self):
            pass


class CalcTest(unittest.TestCase):
    def test_add(self):
        self.assertEqual(2, 1 + 1)

    def setUp(self):
        pass


class DerivedTest(CalcTest):
    def test_derived(self):
        pass


class Helper:
    def test_ignored(self):
        pass


if __name__ == "__main__":
    unittest.main()
