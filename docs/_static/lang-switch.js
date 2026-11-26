// Adds an English / Türkçe switch under the search box of the Read the Docs theme.
// The English edition is served at the site root and the Turkish one under /tr/.
(function () {
  "use strict";
  function init() {
  var options = document.getElementById("documentation_options");
  var root = (options && options.dataset.url_root) || "./";
  var turkish = document.documentElement.lang === "tr";
  var bookRoot = new URL(root, location.href);
  var siteRoot = turkish ? new URL("../", bookRoot) : bookRoot;
  var otherRoot = turkish ? siteRoot : new URL("tr/", siteRoot);
  var page = location.pathname.slice(bookRoot.pathname.length);
  var target = new URL(page, otherRoot).href;
  var fallback = new URL("index.html", otherRoot).href;

  function link(text, lang, href, current) {
    var a = document.createElement("a");
    a.textContent = text;
    a.lang = lang;
    a.href = href;
    a.style.cssText = "display:inline;width:auto;padding:0 .5em;color:#fcfcfc;" + (current ? "font-weight:700;text-decoration:underline" : "opacity:.85");
    if (current) { a.setAttribute("aria-current", "true"); return a; }
    a.addEventListener("click", function (event) {
      if (location.protocol === "file:") { return; }
      event.preventDefault();
      fetch(href, { method: "HEAD" })
        .then(function (r) { location.href = r.ok ? href : fallback; })
        .catch(function () { location.href = href; });
    });
    return a;
  }

  var box = document.querySelector(".wy-side-nav-search");
  if (!box) { return; }
  var bar = document.createElement("div");
  bar.className = "language-switch";
  bar.style.cssText = "margin-top:.6em;font-size:90%";
  bar.appendChild(link("English", "en", turkish ? target : location.href, !turkish));
  bar.appendChild(document.createTextNode("|"));
  bar.appendChild(link("Türkçe", "tr", turkish ? location.href : target, turkish));
  box.appendChild(bar);
  }
  if (document.readyState === "loading") { document.addEventListener("DOMContentLoaded", init); } else { init(); }
})();
