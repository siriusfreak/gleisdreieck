import unittest

from python.lib import add


class FailingTest(unittest.TestCase):
    def test_passes(self):
        self.assertEqual(add(1, 1), 2)

    def test_fails(self):
        self.assertEqual(add(1, 1), 3, "deliberate failure")


if __name__ == "__main__":
    unittest.main(verbosity=2)
