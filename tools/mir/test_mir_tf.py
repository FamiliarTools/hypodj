# SPDX-License-Identifier: AGPL-3.0-or-later
# AGPL because it imports mir_tf, which imports the AGPL-3.0 essentia module in-process.
"""Tests for the pure parts of mir_tf.py (no TensorFlow, no audio):
python3 -m unittest tools/mir/test_mir_tf.py"""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mir_tf  # noqa: E402  (does not import essentia until main())


class PlanSegments(unittest.TestCase):
    def test_short_track_is_one_segment(self):
        self.assertEqual(mir_tf.plan_segments(45, 60, 7200), [(0.0, 45)])

    def test_a_track_within_the_cap_is_covered_contiguously(self):
        segs = mir_tf.plan_segments(250, 60, 7200)
        self.assertEqual(segs[0][0], 0.0)
        self.assertAlmostEqual(sum(n for _, n in segs), 250)
        for (s0, n0), (s1, _) in zip(segs, segs[1:]):
            self.assertAlmostEqual(s0 + n0, s1)

    def test_a_sliver_of_tail_is_folded_into_the_last_segment(self):
        segs = mir_tf.plan_segments(125, 60, 7200)  # 60 + 60 + 5
        self.assertEqual(len(segs), 2)
        self.assertAlmostEqual(sum(n for _, n in segs), 125)

    def test_a_long_track_is_sampled_across_its_whole_length_within_the_cap(self):
        segs = mir_tf.plan_segments(10 * 3600, 60, 7200)
        self.assertEqual(len(segs), 120)
        self.assertLessEqual(sum(n for _, n in segs), 7200)
        self.assertEqual(segs[0][0], 0.0)
        self.assertGreater(segs[-1][0], 9 * 3600)  # reaches the end, not just the start
        self.assertTrue(all(s + n <= 10 * 3600 for s, n in segs))

    def test_small_segment_sizes_still_segment_and_never_exceed_the_cap(self):
        segs = mir_tf.plan_segments(600, 20, 7200)
        self.assertEqual(len(segs), 30)  # 20 s each, not folded into one
        self.assertLessEqual(max(n for _, n in mir_tf.plan_segments(600, 60, 30)), 60)
        self.assertLessEqual(sum(n for _, n in mir_tf.plan_segments(5000, 60, 30)), 60 + 1e-9)
        # an absurd segment size is clamped, so the loop is bounded
        self.assertLessEqual(len(mir_tf.plan_segments(3600, 0.001, 7200)), 360)

    def test_nothing_to_plan(self):
        self.assertEqual(mir_tf.plan_segments(0), [])

    def test_the_default_cap_and_segment_are_documented_values(self):
        self.assertEqual((mir_tf.SEGMENT_S, mir_tf.MAX_S), (60.0, 7200.0))


class Pooling(unittest.TestCase):
    def test_running_mean_equals_the_mean_over_all_rows(self):
        try:
            import numpy  # noqa: F401
        except ImportError:
            self.skipTest("numpy not installed")
        p = mir_tf.Pool()
        p.add([[1.0, 2.0], [3.0, 4.0]])
        p.add([[5.0, 6.0]])
        p.add([])
        self.assertEqual(p.n, 3)
        self.assertEqual(p.mean(), [3.0, 4.0])
        self.assertEqual(mir_tf.Pool().mean(), [])


if __name__ == "__main__":
    unittest.main()
