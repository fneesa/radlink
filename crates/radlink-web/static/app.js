// RADLINK web UI. No framework and no build step.
// All text is inserted with textContent to be safe from HTML injection.
(function () {
  "use strict";

  const STEP_LABELS = [
    ["usb", "USB"],
    ["driver", "Driver"],
    ["port", "COM port"],
    ["cable", "Cable"],
    ["radio", "Radio"],
  ];

  const STATE_LABELS = {
    done: "Done",
    warning: "Needs attention",
    failed: "Failed",
    pending: "Pending",
    not_available: "Not available",
  };

  const MAX_LOG = 50;
  const log = [];

  const $ = (id) => document.getElementById(id);
  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  };

  function setConn(ok) {
    const pill = $("conn");
    pill.textContent = ok ? "Connected" : "Disconnected — retrying…";
    pill.className = ok ? "pill live" : "pill muted";
  }

  function renderStep(label, step) {
    const box = el("div", "step " + step.state);
    box.appendChild(el("div", "name", label + " · " + (STATE_LABELS[step.state] || step.state)));
    box.appendChild(el("div", "detail", step.detail));
    return box;
  }

  function renderDevice(view) {
    const card = el("article", "card");
    const head = el("div", "device-head");
    head.appendChild(el("h2", null, view.device.description));
    const vidpid = "VID " + hex4(view.device.vid) + " · PID " + hex4(view.device.pid);
    head.appendChild(el("span", "pill", vidpid));
    card.appendChild(head);

    card.appendChild(el("p", "summary", view.report.summary));

    const steps = el("div", "steps");
    const stepByKey = { usb: view.report.usb, driver: view.report.driver,
                        port: view.report.port, cable: view.report.cable,
                        radio: view.report.radio };
    for (const [key, label] of STEP_LABELS) {
      steps.appendChild(renderStep(label, stepByKey[key]));
    }
    card.appendChild(steps);

    const facts = el("div", "facts");
    facts.appendChild(el("span", null, "Port: " + (view.device.com_port || "—")));
    facts.appendChild(el("span", null, "Serial: " + maskSerial(view.device.serial)));
    card.appendChild(facts);
    return card;
  }

  function hex4(n) {
    return n.toString(16).toUpperCase().padStart(4, "0");
  }

  // Display only: the serial shows just its last 4 characters.
  function maskSerial(serial) {
    if (!serial) return "—";
    return serial.length <= 4 ? "****" : "****" + serial.slice(-4);
  }

  function render(state) {
    const mode = $("mode");
    mode.textContent = state.mode === "demo" ? "Demo mode (simulated)" : "Real device";
    mode.className = "pill " + (state.mode === "demo" ? "demo" : "live");

    $("source-message").textContent = state.source_message
      || (state.source_ok ? "Device source active" : "Source unavailable");

    const container = $("devices");
    container.replaceChildren();
    if (state.devices.length === 0) {
      const empty = el("div", "card empty");
      empty.appendChild(el("p", "big", state.source_ok ? "Waiting for device" : "Source unavailable"));
      empty.appendChild(el("p", null, state.source_ok
        ? "Plug the USB cable into the computer. No need to press any button on the radio."
        : "Detection cannot run in this mode yet."));
      container.appendChild(empty);
    } else {
      for (const view of state.devices) container.appendChild(renderDevice(view));
    }
  }

  function addLog(text) {
    const time = new Date().toLocaleTimeString("en-GB");
    log.unshift(time + " — " + text);
    if (log.length > MAX_LOG) log.length = MAX_LOG;
    const list = $("log");
    list.replaceChildren(...log.map((line) => el("li", null, line)));
  }

  function describeEvent(ev) {
    switch (ev.type) {
      case "arrived": return "Stable device detected: " + ev.device.description;
      case "removed": return "Device removed";
      case "source_status": return ev.message;
      default: return "Event: " + ev.type;
    }
  }

  async function refresh() {
    try {
      const res = await fetch("/api/state", { cache: "no-store" });
      if (!res.ok) throw new Error("HTTP " + res.status);
      render(await res.json());
    } catch (err) {
      addLog("Failed to fetch status: " + err.message);
    }
  }

  function connect() {
    const es = new EventSource("/api/events");
    es.onopen = () => { setConn(true); refresh(); };
    es.onerror = () => setConn(false);
    es.addEventListener("monitor", (msg) => {
      try {
        const ev = JSON.parse(msg.data);
        addLog(describeEvent(ev));
      } catch (_) {
        addLog("Event could not be read");
      }
      refresh();
    });
    es.addEventListener("resync", () => {
      addLog("Some events were missed; status reloaded");
      refresh();
    });
  }

  async function saveProfile(ev) {
    ev.preventDefault();
    const out = $("profile-result");
    try {
      const res = await fetch("/api/profile", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(Object.fromEntries(new FormData(ev.target))),
      });
      const text = await res.text();
      if (!res.ok) {
        let issues = [text];
        try { issues = JSON.parse(text).issues; } catch (_) { /* plain text */ }
        out.textContent = "Not saved. " + issues.join(" · ");
        return;
      }
      const link = el("a");
      link.href = URL.createObjectURL(new Blob([text], { type: "application/toml" }));
      link.download = "radio-profile.toml";
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 1000);
      out.textContent = "Saved as radio-profile.toml. Open it in the Gateway dashboard under \"Add a radio\".";
    } catch (err) {
      out.textContent = "Not saved: " + err.message;
    }
  }

  document.addEventListener("DOMContentLoaded", () => {
    $("profile").addEventListener("submit", saveProfile);
    refresh();
    connect();
  });
})();
