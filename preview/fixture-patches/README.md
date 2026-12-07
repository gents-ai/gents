# Fixture patches outside the preview tree

These two patches extend the Gents tree for the two-home planned handover
fixture. They were applied during qualification and then removed from the
consumer tree, which stays without them. They apply in this order on top of
this branch:

1. `planned-promotion.patch` adds `gents vera promote-backup`, promoting a
   stopped Vera backup at its certified planned takeover cut.
2. `prepare-backup-promotion.patch` adds the preparation step for that
   promotion under `document_acp/voter_staging/prepare_promotion.rs`.

```sh
git apply preview/fixture-patches/planned-promotion.patch
git apply preview/fixture-patches/prepare-backup-promotion.patch
```
