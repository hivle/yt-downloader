using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows.Automation;

namespace YtDownloader;

public static class BrowserUrlService
{
    private static readonly string[] BrowserClasses =
    {
        "Chrome_WidgetWin_1",   // Chrome, Edge, Brave, Opera, Vivaldi, Arc, etc.
        "MozillaWindowClass",    // Firefox
    };

    public static (string? Url, string? BrowserWindowTitle) TryGetTopmostBrowserUrl(IntPtr selfHwnd)
    {
        foreach (var hwnd in EnumerateZOrder())
        {
            if (hwnd == selfHwnd) continue;
            if (!IsWindowVisible(hwnd)) continue;
            if (IsIconic(hwnd)) continue;

            var cls = GetWindowClass(hwnd);
            if (Array.IndexOf(BrowserClasses, cls) < 0) continue;

            var url = ReadAddressBar(hwnd);
            if (!string.IsNullOrWhiteSpace(url))
                return (NormalizeUrl(url), GetWindowTitle(hwnd));
        }
        return (null, null);
    }

    private static string NormalizeUrl(string raw)
    {
        raw = raw.Trim();
        if (raw.StartsWith("http://", StringComparison.OrdinalIgnoreCase)) return raw;
        if (raw.StartsWith("https://", StringComparison.OrdinalIgnoreCase)) return raw;
        return "https://" + raw;
    }

    // Address-bar accessible name across Windows display languages.
    // Lowercased haystack is searched for any of these substrings.
    // Pass 2 in ReadAddressBar acts as a fallback for any locale we miss here.
    private static readonly string[] AddressBarKeywords =
    {
        // English
        "address", "url", "search", "location",
        // Chinese (Simplified & Traditional)
        "地址", "网址", "網址", "搜索", "搜尋",
        // Japanese
        "アドレス", "検索",
        // Korean
        "주소", "검색",
        // French
        "adresse", "recherche", "barre",
        // German
        "adresse", "suche", "leiste",
        // Spanish
        "dirección", "barra", "búsqueda",
        // Italian
        "indirizzo", "ricerca",
        // Portuguese
        "endereço", "pesquisa",
        // Russian / Ukrainian
        "адрес", "поиск", "адреса",
        // Polish
        "pasek", "adresu", "wyszukiwania",
        // Dutch
        "zoek", "balk",
        // Turkish
        "adres", "arama", "çubuğu",
        // Vietnamese
        "địa chỉ", "tìm kiếm",
        // Indonesian / Malay
        "alamat", "penelusuran",
        // Arabic
        "العنوان", "البحث",
        // Hebrew
        "כתובת", "חיפוש",
        // Hindi
        "पता", "खोज",
        // Thai
        "ที่อยู่", "ค้นหา",
    };

    private static readonly Regex UrlLikeRegex = new(
        @"^(?:https?://|[a-z0-9][a-z0-9\-]*\.[a-z]{2,})",
        RegexOptions.IgnoreCase | RegexOptions.Compiled);

    private static string? ReadAddressBar(IntPtr hwnd)
    {
        try
        {
            var root = AutomationElement.FromHandle(hwnd);
            if (root is null) return null;

            // Fast path: walk only the browser's own UI (tabs, toolbar, address bar)
            // and skip the web page itself, which can hold thousands of elements
            // and take seconds to scan on a slow PC.
            var fast = PickAddressBar(CollectEditsOutsidePage(root));
            if (fast is not null) return fast;

            // Fallback: the old full search, for browsers that expose their UI oddly.
            var all = root.FindAll(
                TreeScope.Descendants,
                new PropertyCondition(AutomationElement.ControlTypeProperty, ControlType.Edit));
            return PickAddressBar(all.Cast<AutomationElement>().ToList());
        }
        catch { }
        return null;
    }

    private static List<AutomationElement> CollectEditsOutsidePage(AutomationElement root)
    {
        const int maxDepth = 25, maxNodes = 3000;
        var edits = new List<AutomationElement>();
        var walker = TreeWalker.ControlViewWalker;
        var queue = new Queue<(AutomationElement El, int Depth)>();
        queue.Enqueue((root, 0));
        var visited = 0;

        while (queue.Count > 0 && visited++ < maxNodes)
        {
            var (el, depth) = queue.Dequeue();
            ControlType type;
            try { type = el.Current.ControlType; } catch { continue; }

            if (depth > 0 && type == ControlType.Document) continue; // the web page
            if (type == ControlType.Edit) edits.Add(el);
            if (depth >= maxDepth) continue;

            AutomationElement? child = null;
            try { child = walker.GetFirstChild(el); } catch { }
            while (child is not null)
            {
                queue.Enqueue((child, depth + 1));
                try { child = walker.GetNextSibling(child); } catch { break; }
            }
        }
        return edits;
    }

    private static string? PickAddressBar(IReadOnlyList<AutomationElement> edits)
    {
        // Pass 1: name-matched edit (handles localized address-bar labels).
        foreach (var edit in edits)
        {
            string name;
            try { name = (edit.Current.Name ?? "").ToLowerInvariant(); } catch { continue; }
            if (!NameLooksLikeAddressBar(name)) continue;
            var value = TryReadValue(edit);
            if (!string.IsNullOrWhiteSpace(value)) return value;
        }

        // Pass 2: any edit whose value already looks like a URL.
        // Catches browsers/locales whose address bar has no recognizable name.
        foreach (var edit in edits)
        {
            var value = TryReadValue(edit);
            if (!string.IsNullOrWhiteSpace(value) && UrlLikeRegex.IsMatch(value!.Trim()))
                return value;
        }
        return null;
    }

    private static bool NameLooksLikeAddressBar(string lowerName)
    {
        foreach (var kw in AddressBarKeywords)
            if (lowerName.Contains(kw)) return true;
        return false;
    }

    private static string? TryReadValue(AutomationElement edit)
    {
        try
        {
            if (!edit.TryGetCurrentPattern(ValuePattern.Pattern, out var patObj)) return null;
            return patObj is ValuePattern vp ? vp.Current.Value : null;
        }
        catch { return null; }
    }

    private const uint GW_HWNDNEXT = 2;

    [DllImport("user32.dll")] private static extern IntPtr GetTopWindow(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr hWnd, uint uCmd);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll")] private static extern bool IsIconic(IntPtr hWnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetClassName(IntPtr hWnd, StringBuilder lpClassName, int nMaxCount);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);

    private static IEnumerable<IntPtr> EnumerateZOrder()
    {
        var h = GetTopWindow(IntPtr.Zero);
        while (h != IntPtr.Zero)
        {
            yield return h;
            h = GetWindow(h, GW_HWNDNEXT);
        }
    }

    private static string GetWindowClass(IntPtr h)
    {
        var sb = new StringBuilder(256);
        GetClassName(h, sb, sb.Capacity);
        return sb.ToString();
    }

    private static string GetWindowTitle(IntPtr h)
    {
        var sb = new StringBuilder(512);
        GetWindowText(h, sb, sb.Capacity);
        return sb.ToString();
    }
}
