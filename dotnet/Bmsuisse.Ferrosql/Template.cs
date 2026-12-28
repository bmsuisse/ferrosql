using System.Collections;
using System.Globalization;
using System.Runtime.CompilerServices;

namespace Bmsuisse.Ferrosql;

public record TemplateOptions : DialectOptions
{
    public bool? Pretty { get; init; }
    public bool? Identify { get; init; }
}

public record BindOptions : TemplateOptions
{
    /// <summary>dollar ($1), qmark (?), atp (@p1), colon (:1) or pyformat (%s).</summary>
    public string? ParamStyle { get; init; }
}

public record BoundSql(string Sql, IReadOnlyList<object?> Params);

/// <summary>A composable SQL sub-template created by <see cref="Sql.Fragment"/>.</summary>
public sealed class SqlFragment
{
    internal SqlFragment(List<string> texts, List<(object? Value, string Format)> slots) =>
        (Texts, Slots) = (texts, slots);

    internal List<string> Texts { get; }
    internal List<(object? Value, string Format)> Slots { get; }

    /// <summary>Whether this fragment has no slots and only whitespace in its static text.</summary>
    public bool IsEmpty => Slots.Count == 0 && Texts.All(string.IsNullOrWhiteSpace);
}

/// <summary>
/// Captures an interpolated SQL string without formatting values into text, preventing SQL injection.
/// Specs: <c>:i</c>/<c>:ident</c>, <c>:table</c>, <c>:column</c>, <c>:l</c>/<c>:literal</c>, <c>:q</c>.
/// </summary>
[InterpolatedStringHandler]
public readonly struct SqlTemplate
{
    internal readonly List<string> Texts;
    internal readonly List<(object? Value, string Format)> Slots;

    public SqlTemplate(int literalLength, int formattedCount)
    {
        Texts = new List<string>(formattedCount + 1) { string.Empty };
        Slots = new List<(object? Value, string Format)>(formattedCount);
    }

    public void AppendLiteral(string value)
    {
        Texts[^1] += value;
    }

    public void AppendFormatted<T>(T value) => AppendFormatted(value, null);

    public void AppendFormatted<T>(T value, string? format)
    {
        Slots.Add((value, format ?? string.Empty));
        Texts.Add(string.Empty);
    }

    internal sealed record EncodedTemplate(List<string> Texts, string[][] Slots, object[] Args);

    internal static EncodedTemplate EncodeTemplate(
        List<string> texts,
        List<(object? Value, string Format)> slots,
        List<object?>? bound)
    {
        var encodedSlots = new string[slots.Count][];
        var encodedArgs = new object[slots.Count];
        for (var idx = 0; idx < slots.Count; idx++)
        {
            var (raw, format) = slots[idx];
            var name = $"arg{idx}";
            if (format is "i" or "ident" or "table" or "column" or "l" or "literal")
            {
                encodedSlots[idx] = [name, format];
                encodedArgs[idx] = EncodeLiteral(raw, name, inList: false);
            }
            else if (format == "q")
            {
                if (raw is not SqlFragment frag)
                    throw new FerrosqlException(new Failure("value", $"{{{name}:q}} needs a SqlFragment", null, null, null));
                encodedSlots[idx] = [name, "q"];
                encodedArgs[idx] = new
                {
                    kind = "fragment",
                    value = EncodeTemplate(frag.Texts, frag.Slots, bound),
                };
            }
            else if (format == string.Empty && bound is not null)
            {
                encodedSlots[idx] = [name, string.Empty];
                if (raw is SqlFragment frag)
                {
                    encodedArgs[idx] = new
                    {
                        kind = "fragment",
                        value = EncodeTemplate(frag.Texts, frag.Slots, bound),
                    };
                }
                else if (raw is IEnumerable seq && raw is not string && raw is not byte[])
                {
                    var items = new List<object>();
                    foreach (var item in seq)
                    {
                        if (item is IEnumerable && item is not string && item is not byte[])
                            throw new FerrosqlException(new Failure("value", $"{{{name}}}: a list cannot be nested", null, null, null));
                        var bindIdx = bound.Count;
                        bound.Add(item);
                        items.Add(new { kind = "bind", value = bindIdx });
                    }
                    encodedArgs[idx] = new { kind = "list", value = items };
                }
                else
                {
                    var bindIdx = bound.Count;
                    bound.Add(raw);
                    encodedArgs[idx] = new { kind = "bind", value = bindIdx };
                }
            }
            else if (format == string.Empty)
            {
                encodedSlots[idx] = [name, string.Empty];
                encodedArgs[idx] = raw is SqlFragment frag
                    ? new { kind = "fragment", value = EncodeTemplate(frag.Texts, frag.Slots, null) }
                    : EncodeLiteral(raw, name, inList: false);
            }
            else
            {
                encodedSlots[idx] = [name, format];
                encodedArgs[idx] = EncodeLiteral(raw, name, inList: false);
            }
        }
        return new EncodedTemplate(texts, encodedSlots, encodedArgs);
    }

    private static object EncodeLiteral(object? value, string name, bool inList) => value switch
    {
        null => new { kind = "null" },
        bool b => new { kind = "bool", value = b },
        string s => new { kind = "str", value = s },
        byte[] bytes => new { kind = "bytes", value = bytes.Select(b => (int)b).ToArray() },
        sbyte or byte or short or ushort or int or uint or long or ulong or float or double or decimal
            => new { kind = "number", value = Convert.ToString(value, CultureInfo.InvariantCulture)! },
        DateOnly d => new { kind = "date", value = d.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture) },
        DateTime dt => new { kind = "datetime", value = dt.ToString("yyyy-MM-dd HH:mm:ss.FFFFFF", CultureInfo.InvariantCulture) },
        DateTimeOffset dto => new { kind = "datetime", value = dto.ToString("yyyy-MM-dd HH:mm:ss.FFFFFFzzz", CultureInfo.InvariantCulture) },
        SqlFragment frag when !inList => new
        {
            kind = "fragment",
            value = EncodeTemplate(frag.Texts, frag.Slots, null),
        },
        IEnumerable seq when !inList => EncodeList(seq, name),
        _ => throw new FerrosqlException(
            new Failure("value", $"{{{name}}}: cannot write a {value.GetType().Name} into SQL", null, null, null)),
    };

    private static object EncodeList(IEnumerable seq, string name)
    {
        var items = new List<object>();
        foreach (var item in seq)
            items.Add(EncodeLiteral(item, name, inList: true));
        return new { kind = "list", value = items };
    }
}
