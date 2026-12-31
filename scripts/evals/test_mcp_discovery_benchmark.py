import unittest

from mcp_discovery_benchmark import catalog, discover, page, rank, timings


class DiscoveryBenchmark(unittest.TestCase):
    def test_listing_and_eligibility(self):
        rows = list(discover(catalog(1000), ""))
        self.assertEqual(len(rows), 1004)
        self.assertEqual({key.split("/")[0] for key, _ in rows}, {"office", "billing", "support"})
        self.assertEqual(rank(rows, " ", "bounded"), rows)

    def test_split_words_and_exact_identifier(self):
        rows = list(discover(catalog(0), "archive invoice"))
        self.assertEqual(rows[0][0], "office/archive_project")
        self.assertEqual(rank(rows, "archive invoice", "lexical")[0][0], "billing/archive_invoice")
        self.assertEqual(rank(rows, "create_invoice", "exact")[0][0], "office/create_invoice")

    def test_bounded_pass_and_paging(self):
        rows = list(discover(catalog(1000), "project"))
        ordered = rank(rows, "project", "bounded")
        self.assertEqual(ordered, rank(rows[::-1], "project", "bounded"))
        offset = 0
        collected = []
        while offset is not None:
            visible, offset = page(ordered, offset)
            collected.extend(visible)
        self.assertCountEqual(collected, rows)
        self.assertEqual(collected, ordered)

    def test_percentiles(self):
        self.assertEqual(timings([i * 1000 for i in range(1, 101)]), (50.5, 95))
