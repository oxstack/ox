"""Keep the stock session-history readers narrow and read-only."""
import re
import tomllib
from pathlib import Path


def check(desktop: Path):
    allowed = tomllib.loads((desktop / "ci/migration.toml").read_text())["stock_read_only"]
    readers = {
        "claude/catalog.rs",
        "claude/catalog/history.rs",
        "claude/catalog/sidecars.rs",
        "store/antigravity/history.rs",
    }
    if set(allowed) != readers:
        raise SystemExit("Unexpected stock_read_only history filesystem exception")
    for source in (desktop / "ox-desk-core/src").rglob("*.rs"):
        relative = source.relative_to(desktop / "ox-desk-core/src").as_posix()
        code = source.read_text().split("#[cfg(test)]", 1)[0]
        if relative in readers:
            writes = r"(?:\.(?:write|append|create|truncate)\(true\)|(?:fs|File)::(?:write|create\w*|remove\w*|rename|copy)|write_all\()"
            if re.search(writes, code):
                raise SystemExit(f"Stock history reader {relative} must stay read-only")
        elif re.search(r'"(?:\.claude|subagents|[^"]*\.jsonl)"', code) and (
            "read_dir(" in code or "File::open(" in code or "OpenOptions::" in code
        ):
            raise SystemExit(f"{relative} may not read stock session history")
