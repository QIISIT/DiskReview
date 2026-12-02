"""Catch Cyrillic text that bypasses the UI translation lookups."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
RUST = ROOT / "crates"
UI = RUST / "diskreview-desktop/ui"
ENGLISH = json.loads((RUST / "diskreview-core/locales/en.json").read_text(encoding="utf-8"))
STRING = re.compile(r'"(?:[^"\\\n]|\\.)*"')
CYRILLIC = re.compile(r"[\u0400-\u04ff]")
LOOKUP = re.compile(r"(?:Locale\.text|i18n::text|localized_format!)\(\s*$")


def untranslated(source, every_literal=True):
    for match in STRING.finditer(source):
        raw = match.group(0)
        if not CYRILLIC.search(raw):
            continue
        prefix = source[max(0, match.start() - 90):match.start()]
        routed = LOOKUP.search(prefix)
        if routed:
            if json.loads(raw) not in ENGLISH:
                yield source.count("\n", 0, match.start()) + 1, raw
        elif every_literal or re.search(r"\b(?:window|root)\.set_\w+\(\s*$", prefix):
            yield source.count("\n", 0, match.start()) + 1, raw


class LocalizationTests(unittest.TestCase):
    def test_ui_literals_are_compiled_through_the_english_catalog(self):
        for path in UI.rglob("*.slint"):
            with self.subTest(path=path.name):
                self.assertEqual([], list(untranslated(path.read_text(encoding="utf-8"))))

    def test_direct_desktop_widget_text_uses_the_catalog(self):
        for path in (RUST / "diskreview-desktop/src").rglob("*.rs"):
            with self.subTest(path=path.relative_to(RUST)):
                source = path.read_text(encoding="utf-8")
                self.assertEqual([], list(untranslated(source, every_literal=False)))

    def test_audited_rust_presentation_paths_translate_before_rendering(self):
        presentation = [
            ("diskreview-core/src/scan.rs", "impl Status {", "#[derive(Debug, Serialize)]"),
            ("diskreview-core/src/operations.rs", "pub(crate) fn process(", "fn same_entry("),
            ("diskreview-desktop/src/controller.rs", "fn journal_text(", "fn registry_summary("),
            ("diskreview-desktop/src/controller.rs",
             "let mode = if depth == Depth::Quick {", "window.set_section(1);"),
            ("diskreview-desktop/src/update/windows.rs", "pub fn apply(", None),
        ]
        for name, first, last in presentation:
            source = (RUST / name).read_text(encoding="utf-8")
            start = source.index(first)
            end = source.index(last, start) if last is not None else len(source)
            with self.subTest(file=name, function=first):
                self.assertEqual([], list(untranslated(source[start:end])))

    def test_detector_catches_untranslated_direct_text(self):
        self.assertTrue(list(untranslated('Text { text: "Ошибка"; }')))
        self.assertTrue(list(untranslated('window.set_status("Ошибка".into())', every_literal=False)))
        self.assertTrue(list(untranslated('Locale.text("Нет такого ключа перевода")')))
        self.assertFalse(list(untranslated('Locale.text("Ошибка")')))
