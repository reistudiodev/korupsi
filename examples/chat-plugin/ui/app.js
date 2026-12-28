// Chat panel. Talks to the plugin process through the editor:
//   JS → plugin: window.webkit.messageHandlers.pluginBridge.postMessage({type, ...})
//   plugin → JS: window.onPluginMessage({type, ...})
(() => {
  "use strict";

  const log = document.getElementById("log");
  const empty = document.getElementById("empty");
  const form = document.getElementById("composer");
  const input = document.getElementById("input");
  const send = document.getElementById("send");

  function post(message) {
    const bridge = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.pluginBridge;
    if (bridge) bridge.postMessage(message);
  }

  function append(text, direction) {
    if (empty) empty.remove();
    const el = document.createElement("div");
    el.className = "msg " + direction;
    el.textContent = text; // never innerHTML: plugin text is data, not markup
    log.appendChild(el);
    log.scrollTop = log.scrollHeight;
  }

  function autosize() {
    input.style.height = "auto";
    input.style.height = input.scrollHeight + "px";
    send.disabled = input.value.trim() === "";
  }

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const text = input.value.trim();
    if (!text) return;
    append(text, "out");
    post({ type: "chat:send", text });
    input.value = "";
    autosize();
  });

  input.addEventListener("input", autosize);
  input.addEventListener("keydown", (event) => {
    // Return sends, Shift-Return inserts a newline (as in Messages).
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      form.requestSubmit();
    }
  });

  window.onPluginMessage = (message) => {
    if (!message || typeof message.type !== "string") return;
    if (message.type === "chat:response") append(String(message.text ?? ""), "in");
  };
})();
