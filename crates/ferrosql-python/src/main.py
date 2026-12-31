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
    parser.add_argument("-V", "--version", action="version", version=f"%(prog)s {ferrosql.__version__}")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("lineage", help="serve the lineage web UI for a folder of SQL files")
    checker = commands.add_parser("check", help="report what cannot be read, with --names unknown names")
    checker.add_argument("paths", nargs="+", type=pathlib.Path, help="SQL files, folders, or - for stdin")
    checker.add_argument("--dialect", default="", help="such as databricks or duckdb")
    checker.add_argument("--names", action="store_true", help="also report unknown tables and columns")
    checker.add_argument("--schema", type=pathlib.Path, help="folder whose SQL defines the tables, for --names")
    checker.epilog = (
        "--names may report a valid name in rare statements, so it is not for a hook which blocks. "
        "A folder of CREATE TABLE statements alone checks table names and the columns they list. "
        "Where the columns of a table are not certain, they are not checked."
    )
    command = commands.add_parser("format", help="format SQL files in place")
    command.add_argument("files", nargs="+", type=pathlib.Path, help="or - to format stdin to stdout")
    command.add_argument("--check", action="store_true", help="write nothing; exit with 1 if a file would change")
    command.add_argument("--dialect", help="such as databricks or duckdb")
    command.add_argument("--style", choices=["default", "sqlfmt"], default="default")
    command.add_argument("--indent", type=int)
    command.add_argument("--width", type=int)
    command.add_argument("--keyword-case", choices=["preserve", "upper", "lower"])
    command.add_argument("--comma", choices=["trailing", "leading"])
    options = vars(parser.parse_args())
    if options.pop("command") == "check":
        if options["schema"] and not options["names"]:
            checker.error("--schema needs --names")
        try:
            found = ferrosql._check_paths(**options)
        except RuntimeError as error:
            checker.error(str(error))
        for line in found:
            print(line)
        if found and not options["dialect"]:
            print("hint: no --dialect was given; name the one of the files, such as databricks", file=sys.stderr)
        sys.exit(1 if found else 0)
    files, check = options.pop("files"), options.pop("check")
    try:
        ferrosql.format_sql("", **options)
    except (ValueError, OverflowError, ferrosql.SqlglotError) as error:
        command.error(str(error))

    status = 0
    for path in files:
        stdin = str(path) == "-"
        name = "<stdin>" if stdin else path
        try:
            # Bytes, so that no line break is translated
            source = (sys.stdin.buffer.read() if stdin else path.read_bytes()).decode()
            found = ferrosql.format_sql(source, **options)
            changed = found.sql != source
            if stdin and not check:
                sys.stdout.buffer.write(found.sql.encode())
            elif changed and not check:
                path.write_bytes(found.sql.encode())
        except (OSError, UnicodeDecodeError) as error:
            print(f"{name}: {error}", file=sys.stderr)
            status = 2
            continue
        for statement in found.unchanged:
            print(f"{name}:{statement.line}: not formatted: {statement.reason}", file=sys.stderr)
        # a filter has only its exit code to say that the text is not formatted
        if stdin and found.unchanged:
            status = max(status, 1)
        if changed and check:
            status = max(status, 1)
        # stdout is the SQL
        if changed and (check or not stdin):
            print(f"{'would format' if check else 'formatted'} {name}", file=sys.stderr if stdin else sys.stdout)
    sys.exit(status)


if __name__ == "__main__":
    main()
