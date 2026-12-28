using System.Runtime.InteropServices;
using System.Text.Json;

namespace Bmsuisse.Ferrosql;

/// <summary>SQL parser and transpiler. Thread safe. All the logic is in the native library.</summary>
public static class Sql
{
    /// <summary>One SQL string per statement.</summary>
    public static IReadOnlyList<string> Transpile(string sql, TranspileOptions? options = null)
    {
        options ??= new();
        return Call<string[]>(Native.ferrosql_transpile, new
        {
            sql,
            options.Read,
            options.Write,
            options.Pretty,
            options.Identify,
            options.Strict,
        });
    }

    /// <summary><see cref="Transpile"/> within one dialect, pretty by default.</summary>
    public static IReadOnlyList<string> Format(string sql, FormatOptions? options = null)
    {
        options ??= new();
        return Call<string[]>(Native.ferrosql_format, new
        {
            sql,
            options.Dialect,
            options.Pretty,
            options.Identify,
            options.Strict,
        });
    }

    /// <summary>The syntax tree of every statement; null for an empty one.</summary>
    public static IReadOnlyList<IReadOnlyList<Payload>?> Parse(string sql, DialectOptions? options = null) =>
        Call<Payload[]?[]>(Native.ferrosql_parse, new { sql, options?.Dialect });

    /// <summary>
    /// Problems of a query against the schema: table name, possibly dotted, to its columns, or null
    /// if they are not known.
    /// </summary>
    public static IReadOnlyList<Diagnostic> Check(
        string sql, IEnumerable<KeyValuePair<string, string[]?>> schema, CheckOptions? options = null) =>
        Call<Found[]>(Native.ferrosql_check, new
        {
            sql,
            options?.Dialect,
            schema = Tables(schema, options?.Incomplete),
        }).Select(f => new Diagnostic(f.Kind, f.Utf16Start, f.Utf16End, f.Message, f.Suggestions)).ToArray();

    /// <summary>What each output column of one query comes from.</summary>
    public static IReadOnlyList<OutputColumn> PartialLineage(string sql, PartialLineageOptions? options = null) =>
        Call<OutputColumn[]>(Native.ferrosql_partial_lineage, new
        {
            sql,
            options?.Dialect,
            schema = Tables(options?.Schema ?? [], null),
        });

    /// <summary>What each statement of a script reads and writes.</summary>
    public static IReadOnlyList<StatementFacts> QueryFacts(string sql, FactsOptions? options = null)
    {
        options ??= new();
        return Call<StatementFacts[]>(Native.ferrosql_query_facts, new
        {
            sql,
            options.Dialect,
            options.Redact,
            knownFunctions = options.KnownFunctions ?? [],
        });
    }

    /// <summary>Creates a composable SQL sub-template for use in <see cref="Render(SqlTemplate, string)"/> or <see cref="Bind(SqlTemplate, string)"/>.</summary>
    public static SqlFragment Fragment(SqlTemplate template) =>
        new(template.Texts, template.Slots);

    /// <summary>Builds a <c>WHERE ...</c> fragment joined with <c>AND</c>, or an empty fragment if none remain.</summary>
    public static SqlFragment WhereAll(IEnumerable<SqlFragment?> parts) =>
        Join(parts, " AND ", "WHERE ", wrap: true);

    /// <summary>Builds a <c>WHERE ...</c> fragment joined with <c>OR</c>, or an empty fragment if none remain.</summary>
    public static SqlFragment WhereAny(IEnumerable<SqlFragment?> parts) =>
        Join(parts, " OR ", "WHERE ", wrap: true);

    /// <summary>Joins non-empty conditions with <c>AND</c> (parenthesized when 2+).</summary>
    public static SqlFragment AndAll(IEnumerable<SqlFragment?> parts) =>
        Join(parts, " AND ", string.Empty, wrap: true);

    /// <summary>Joins non-empty conditions with <c>OR</c> (parenthesized when 2+).</summary>
    public static SqlFragment OrAll(IEnumerable<SqlFragment?> parts) =>
        Join(parts, " OR ", string.Empty, wrap: true);

    /// <summary>Builds a <c>SET ...</c> fragment joined with <c>, </c>, or an empty fragment if none remain.</summary>
    public static SqlFragment SetAll(IEnumerable<SqlFragment?> parts) =>
        Join(parts, ", ", "SET ", wrap: false);

    /// <summary>Builds an <c>ORDER BY ...</c> fragment joined with <c>, </c>, or an empty fragment if none remain.</summary>
    public static SqlFragment OrderBy(IEnumerable<SqlFragment?> parts) =>
        Join(parts, ", ", "ORDER BY ", wrap: false);

    /// <summary>Joins non-empty fragments with <c>, </c>.</summary>
    public static SqlFragment CommaAll(IEnumerable<SqlFragment?> parts) =>
        Join(parts, ", ", string.Empty, wrap: false);

    /// <summary>Builds a fragment only when <paramref name="value"/> is non-null.</summary>
    public static SqlFragment? Opt<T>(T? value, Func<T, SqlFragment> build) where T : class =>
        value is null ? null : build(value);

    /// <summary>Builds a fragment only when <paramref name="value"/> has a value.</summary>
    public static SqlFragment? Opt<T>(T? value, Func<T, SqlFragment> build) where T : struct =>
        value is { } v ? build(v) : null;

    /// <summary>Builds a quoted column ordering fragment (<c>{column:column} ASC</c>).</summary>
    public static SqlFragment Asc(string column) => Fragment($"{column:column} ASC");

    /// <summary>Builds a quoted column ordering fragment (<c>{column:column} DESC</c>).</summary>
    public static SqlFragment Desc(string column) => Fragment($"{column:column} DESC");

    private static SqlFragment Join(IEnumerable<SqlFragment?> fragments, string sep, string prefix, bool wrap)
    {
        ArgumentNullException.ThrowIfNull(fragments);
        var flatSlots = new List<(object? Value, string Format)>();
        var parts = new List<object>();
        foreach (var frag in fragments)
        {
            if (frag is null)
                continue;
            var slotDefs = new string[frag.Slots.Count][];
            var argIndices = new int[frag.Slots.Count];
            for (var i = 0; i < frag.Slots.Count; i++)
            {
                slotDefs[i] = [$"arg{i}", frag.Slots[i].Format];
                argIndices[i] = flatSlots.Count;
                flatSlots.Add(frag.Slots[i]);
            }
            parts.Add(new { texts = frag.Texts, slots = slotDefs, argIndices });
        }
        var reply = Call<JoinReply>(Native.ferrosql_template_join, new { parts, sep, prefix, wrap });
        return new SqlFragment(reply.Texts, reply.ArgIndices.Select(idx => flatSlots[idx]).ToList());
    }

    /// <summary>Renders an interpolated SQL template with values escaped as SQL literals.</summary>
    public static string Render(SqlTemplate template, string dialect) =>
        Render(template, new TemplateOptions { Dialect = dialect });

    /// <summary>Renders an interpolated SQL template with values escaped as SQL literals.</summary>
    public static string Render(SqlTemplate template, TemplateOptions? options = null)
    {
        options ??= new();
        var parts = SqlTemplate.EncodeTemplate(template.Texts, template.Slots, bound: null);
        return Call<string>(Native.ferrosql_template_render, new
        {
            texts = parts.Texts,
            slots = parts.Slots,
            args = parts.Args,
            options.Dialect,
            options.Pretty,
            options.Identify,
        });
    }

    /// <summary>Builds a parameterized SQL query (<c>$1</c>, <c>?</c>, <c>@p1</c>, <c>:1</c>, <c>%s</c>) from an interpolated template.</summary>
    public static BoundSql Bind(SqlTemplate template, string dialect) =>
        Bind(template, new BindOptions { Dialect = dialect });

    /// <summary>Builds a parameterized SQL query (<c>$1</c>, <c>?</c>, <c>@p1</c>, <c>:1</c>, <c>%s</c>) from an interpolated template.</summary>
    public static BoundSql Bind(SqlTemplate template, BindOptions? options = null)
    {
        options ??= new();
        var bound = new List<object?>();
        var parts = SqlTemplate.EncodeTemplate(template.Texts, template.Slots, bound);
        var reply = Call<BoundReply>(Native.ferrosql_template_bind, new
        {
            texts = parts.Texts,
            slots = parts.Slots,
            args = parts.Args,
            options.Dialect,
            options.Pretty,
            options.Identify,
            options.ParamStyle,
        });
        return new BoundSql(reply.Sql, reply.ParamOrder.Select(idx => bound[idx]).ToArray());
    }

    private sealed record BoundReply(string Sql, int[] ParamOrder);

    private sealed record JoinReply(List<string> Texts, string[][] Slots, int[] ArgIndices);

    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web)
    {
        // The data type of a parsed node nests
        MaxDepth = 1024,
    };

    private static IEnumerable<object> Tables(
        IEnumerable<KeyValuePair<string, string[]?>> schema, IEnumerable<string>? incomplete)
    {
        ArgumentNullException.ThrowIfNull(schema);
        var open = incomplete?.ToHashSet() ?? [];
        return schema.Select(t => new { name = t.Key, columns = t.Value, incomplete = open.Contains(t.Key) });
    }

    private static T Call<T>(Func<byte[], IntPtr> function, object request)
    {
        // The last byte stays 0 and ends the string
        var json = JsonSerializer.SerializeToUtf8Bytes(request, Json);
        Array.Resize(ref json, json.Length + 1);
        var response = function(json);
        try
        {
            var text = Marshal.PtrToStringUTF8(response)
                ?? throw new FerrosqlException(new Failure("other", "no response", null, null, null));
            var reply = JsonSerializer.Deserialize<Reply<T>>(text, Json)!;
            return reply.Error is null ? reply.Ok! : throw new FerrosqlException(reply.Error);
        }
        finally
        {
            Native.ferrosql_free(response);
        }
    }

    private sealed record Reply<T>(T? Ok, Failure? Error);

    private sealed record Found(
        string Kind, int Utf16Start, int Utf16End, string Message, IReadOnlyList<string> Suggestions);
}

internal sealed record Failure(
    string Kind, string Message, int? Line, int? Col, IReadOnlyList<ErrorDetail>? Errors);

internal static class Native
{
    private const string Library = "ferrosql_c";

    [DllImport(Library)] internal static extern IntPtr ferrosql_transpile(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_format(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_parse(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_check(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_partial_lineage(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_query_facts(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_template_render(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_template_bind(byte[] request);
    [DllImport(Library)] internal static extern IntPtr ferrosql_template_join(byte[] request);
    [DllImport(Library)] internal static extern void ferrosql_free(IntPtr response);
}
