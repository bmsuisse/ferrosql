using System.Text.Json;
using System.Text.Json.Serialization;

namespace Bmsuisse.Ferrosql;

public record DialectOptions
{
    /// <summary>Such as "postgres" or "tsql"; the base dialect if null.</summary>
    public string? Dialect { get; init; }
}

public record TranspileOptions
{
    public string? Read { get; init; }
    public string? Write { get; init; }
    public bool? Pretty { get; init; }
    /// <summary>Quote every identifier.</summary>
    public bool? Identify { get; init; }
    /// <summary>Throw on what the target dialect cannot express, instead of dropping it.</summary>
    public bool? Strict { get; init; }
}

public record FormatOptions : DialectOptions
{
    /// <summary>Default true.</summary>
    public bool? Pretty { get; init; }
    public bool? Identify { get; init; }
    public bool? Strict { get; init; }
}

public record CheckOptions : DialectOptions
{
    /// <summary>Tables of the schema which may have more columns.</summary>
    public IEnumerable<string>? Incomplete { get; init; }
}

public record PartialLineageOptions : DialectOptions
{
    /// <summary>Table name, possibly dotted, to its columns, or null if they are not known.</summary>
    public IEnumerable<KeyValuePair<string, string[]?>>? Schema { get; init; }
}

public record FactsOptions : DialectOptions
{
    /// <summary>Literals are ? in predicates, and errors do not quote the SQL. Default true.</summary>
    public bool? Redact { get; init; }
    /// <summary>Functions which read no tables; "udf_*" is a prefix.</summary>
    public IEnumerable<string>? KnownFunctions { get; init; }
}

public class FerrosqlException : Exception
{
    internal FerrosqlException(Failure failure) : base(failure.Message) =>
        (Kind, Line, Col, Errors) = (failure.Kind, failure.Line, failure.Col, failure.Errors ?? []);

    /// <summary>parse, tokenize, unsupported, value, other, request or panic.</summary>
    public string Kind { get; }
    /// <summary>1-based, of the first error of a parse.</summary>
    public int? Line { get; }
    /// <summary>Counts code points.</summary>
    public int? Col { get; }
    public IReadOnlyList<ErrorDetail> Errors { get; }
}

public record ErrorDetail(
    string? Description, int? Line, int? Col, string? StartContext, string? Highlight, string? EndContext);

/// <summary>One node of sqlglot's Expression.dump(): a flat list, the root first.</summary>
public record Payload
{
    /// <summary>Index of the parent.</summary>
    [JsonPropertyName("i")] public int? Parent { get; init; }
    /// <summary>The argument of the parent this is.</summary>
    [JsonPropertyName("k")] public string? ArgKey { get; init; }
    /// <summary>Set if the argument is a list.</summary>
    [JsonPropertyName("a")] public bool IsArray { get; init; }
    /// <summary>Class of an expression.</summary>
    [JsonPropertyName("c")] public string? Class { get; init; }
    /// <summary>Value of a leaf.</summary>
    [JsonPropertyName("v")] public JsonElement? Value { get; init; }
    /// <summary>Data type.</summary>
    [JsonPropertyName("t")] public IReadOnlyList<Payload>? Type { get; init; }
    [JsonPropertyName("o")] public IReadOnlyList<string>? Comments { get; init; }
    /// <summary>Metadata, such as the position of an identifier.</summary>
    [JsonPropertyName("m")] public IReadOnlyDictionary<string, JsonElement>? Meta { get; init; }
}

/// <summary>Start and End are string indexes, End exclusive.</summary>
public record Diagnostic(string Kind, int Start, int End, string Message, IReadOnlyList<string> Suggestions);

public record OutputColumn(
    string Name, IReadOnlyList<string> Sources, IReadOnlyList<string> Unresolved, bool Complete);

public record TableName(string? Catalog, string? Db, string Name);

public record ReadColumn(string Name, IReadOnlyList<string> Sources, bool Complete);

public record ColumnFacts(string Name, IReadOnlyList<TableName> Reads, bool Complete);

public record Predicate(string Clause, string? Sql, IReadOnlyList<ReadColumn> Columns);

public record StatementFacts(
    string Kind,
    IReadOnlyList<TableName> Reads,
    IReadOnlyList<TableName> Writes,
    IReadOnlyList<ColumnFacts> Columns,
    IReadOnlyList<Predicate> Predicates,
    bool Complete,
    IReadOnlyList<string> Incomplete);
