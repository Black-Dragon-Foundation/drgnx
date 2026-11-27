import os

from fixture import one


def test_one():
    assert one() == 1


def test_red_on_request():
    # Red when the run sets FIXTURE_RED=1.
    assert not os.environ.get("FIXTURE_RED")
