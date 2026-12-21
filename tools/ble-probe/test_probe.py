import unittest

import probe


class ProbeTests(unittest.TestCase):
    def test_frame_limits(self):
        self.assertEqual([probe.frame_limit(m) for m in (23, 185, 517)], [20, 182, 512])
        with self.assertRaises(ValueError):
            probe.frame_limit(22)

    def test_repeated_tx_is_normal_but_bad_hop_or_auth_is_not(self):
        cases = [{"case": name, "id": key} for name, key in (
            ("single", "a"), ("fragmented", "b"), ("duplicate", "a"),
            ("hop2", "c"), ("hop0", "d"), ("hop3", "e"), ("broken", "f"))]
        def packet(key, hop=0):
            return dict(id=key, hop=hop, valid=True, e2ee=True)
        good = [packet("a"), packet("b"), packet("c", 1)]
        self.assertTrue(probe.summary(cases, good * 2))
        self.assertFalse(probe.summary(cases, good + [packet("a")] + good))
        for extra in [packet("d"), packet("a", 1), dict(packet("b"), e2ee=False)]:
            self.assertFalse(probe.summary(cases, good * 2 + [extra]))
        self.assertFalse(probe.summary(cases, []))
