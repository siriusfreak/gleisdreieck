import unittest

from python.lib import add


class LibTest(unittest.TestCase):
    def test_add(self):
        self.assertEqual(add(2, 3), 5)

    def test_add_negative(self):
        self.assertEqual(add(-2, 1), -1)


if __name__ == "__main__":
    print("test!")
    unittest.main(verbosity=2)
