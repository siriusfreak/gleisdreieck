import os
import sys

import pytest

from python.lib import add


def test_add():
    assert add(2, 3) == 5


@pytest.mark.parametrize("a,b,expected", [(1, 1, 2), (2, 2, 4)])
def test_add_param(a, b, expected):
    assert add(a, b) == expected


def test_fails():
    assert add(1, 1) == 3, "deliberate failure"


@pytest.mark.skip(reason="skipped on purpose")
def test_skipped():
    pass


if __name__ == "__main__":
    args = [__file__, "-v", "-p", "no:cacheprovider", "-o", "junit_family=xunit1"]
    if "XML_OUTPUT_FILE" in os.environ:
        args.append("--junitxml=" + os.environ["XML_OUTPUT_FILE"])
    sys.exit(pytest.main(args))
