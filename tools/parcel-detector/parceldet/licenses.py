"""Which licences a training image may carry. The model ships in a product, so non-commercial and
share-alike licences are left out, and anything not listed is refused before it is downloaded."""

ALLOWED = frozenset({"CC0-1.0", "CC-BY-2.0", "CC-BY-4.0", "Apache-2.0", "MIT"})

#: Licences that oblige the project to credit the source in ATTRIBUTION.md.
NEEDS_ATTRIBUTION = frozenset({"CC-BY-2.0", "CC-BY-4.0", "Apache-2.0", "MIT"})


class LicenceRefused(ValueError):
    """A source whose licence the shipped model may not be trained on."""


def check(spdx: str, source: str) -> str:
    """The licence, if training on it is allowed; raises LicenceRefused otherwise."""
    if spdx not in ALLOWED:
        raise LicenceRefused(
            f"{source}: licence {spdx!r} is not allowed for a shipped model "
            f"(allowed: {', '.join(sorted(ALLOWED))})"
        )
    return spdx
