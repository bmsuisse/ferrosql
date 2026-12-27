"""`python -m ferrosql`"""

import argparse
import pathlib
import sys

import ferrosql


def main():
    if len(sys.argv) >= 2 and sys.argv[1] == "lineage":
        # without -P or -I, `-m` imports from the current folder, which is the scanned one
        isolate = "-P" if sys.version_info >= (3, 11) else "-I"
        try:
            ferrosql._lineage_app(sys.argv[2:], [sys.executable, isolate, "-m", "ferrosql", "lineage"])
        except KeyboardInterrupt:
            sys.exit(130)
        except RuntimeError as error:
            print(error, file=sys.stderr)
            sys.exit(2)
        return

    parser = argparse.ArgumentParser(prog="ferrosql")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("lineage", help="serve the lineage web UI for a folder of SQL files")
    command = commands.add_parser("format", help="format SQL files in place")
    command.add_argument("files", nargs="+", type=pathlib.Path)
    command.add_argument("--check", action="store_true", help="write nothing; exit with 1 if a file would change")
    command.add_argument("--dialect", help="such as databricks or duckdb")
    command.add_argument("--indent", type=int, default=2)
    command.add_argument("--width", type=int, default=88)
    command.add_argument("--keyword-case", choices=["preserve", "upper", "lower"], default="preserve")
    command.add_argument("--comma", choices=["trailing", "leading"], default="trailing")
    options = vars(parser.parse_args())
    del options["command"]
    files, check = options.pop("files"), options.pop("check")
    try:
        ferrosql.format_sql("", **options)
    except (ValueError, OverflowError, ferrosql.SqlglotError) as error:
        command.error(str(error))

    status = 0
    for path in files:
        try:
            # Bytes, so that no line break is translated
            source = path.read_bytes().decode()
            found = ferrosql.format_sql(source, **options)
            changed = found.sql != source
            if changed and not check:
                path.write_bytes(found.sql.encode())
        except (OSError, UnicodeDecodeError) as error:
            print(f"{path}: {error}", file=sys.stderr)
            status = 2
            continue
        for statement in found.unchanged:
            print(f"{path}:{statement.line}: not formatted: {statement.reason}", file=sys.stderr)
        if changed:
            print(f"{'would format' if check else 'formatted'} {path}")
            if check:
                status = max(status, 1)
    sys.exit(status)


if __name__ == "__main__":
    main()
