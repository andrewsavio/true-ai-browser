(function install(host) {
    "use strict";

    const parse = JSON.parse;
    const stringify = JSON.stringify;
    const call = (op, ...args) => parse(host(op, stringify(args)));
    const wrappers = new Map();
    const state = new WeakMap();
    const token = {};
    const idOf = node => {
        const entry = state.get(node);
        if (!entry) throw new TypeError("Expected a DOM node");
        return entry.id;
    };
    const meta = node => call("node", idOf(node));
    const query = (node, selector) => call("select", idOf(node), String(selector)).map(wrap);

    function wrap(id) {
        if (id === null) return null;
        if (wrappers.has(id)) return wrappers.get(id);
        const { type: kind, name } = call("node", id);
        const type = kind === 1
            ? (name === "CANVAS" ? CanvasElement : Element)
            : kind === 9 ? Document : kind === 11 ? DocumentFragment : Node;
        const node = new type(token, id);
        wrappers.set(id, node);
        return node;
    }

    class Event {
        constructor(type, options = {}) {
            this.type = String(type);
            this.bubbles = Boolean(options.bubbles);
            this.cancelable = Boolean(options.cancelable);
            this.target = null;
            this.currentTarget = null;
            this.defaultPrevented = false;
            this.stopped = false;
        }
        preventDefault() {
            if (this.cancelable) this.defaultPrevented = true;
        }
        stopPropagation() {
            this.stopped = true;
        }
    }

    class Node {
        constructor(key, id) {
            if (key !== token) throw new TypeError("Illegal constructor");
            state.set(this, { id, listeners: new Map() });
        }
        get nodeName() { return meta(this).name; }
        get nodeType() { return meta(this).type; }
        get textContent() { return call("text", idOf(this)); }
        set textContent(value) { call("setText", idOf(this), value == null ? "" : String(value)); }
        get parentNode() { return wrap(meta(this).parent); }
        get parentElement() {
            const parent = this.parentNode;
            return parent instanceof Element ? parent : null;
        }
        get childNodes() { return meta(this).children.map(wrap); }
        get firstChild() { return this.childNodes[0] ?? null; }
        get lastChild() { return this.childNodes.at(-1) ?? null; }
        get ownerDocument() { return this === document ? null : document; }
        appendChild(child) { call("append", idOf(this), idOf(child)); return child; }
        removeChild(child) {
            if (child.parentNode !== this) throw new Error("Node is not a child");
            child.remove();
            return child;
        }
        remove() { call("remove", idOf(this)); }
        addEventListener(type, listener) {
            if (typeof listener !== "function") return;
            const listeners = state.get(this).listeners;
            type = String(type);
            if (!listeners.has(type)) listeners.set(type, new Set());
            listeners.get(type).add(listener);
        }
        removeEventListener(type, listener) {
            state.get(this).listeners.get(String(type))?.delete(listener);
        }
        dispatchEvent(event) {
            if (!(event instanceof Event) || event.currentTarget !== null) {
                throw new TypeError("Expected an event that is not being dispatched");
            }
            event.target = this;
            event.stopped = false;
            const path = [this];
            if (event.bubbles) {
                let parent = this.parentNode;
                while (parent !== null) {
                    path.push(parent);
                    parent = parent.parentNode;
                }
            }
            try {
                for (const node of path) {
                    event.currentTarget = node;
                    const listeners = state.get(node).listeners.get(event.type);
                    for (const listener of [...(listeners ?? [])]) {
                        if (listeners.has(listener)) listener.call(node, event);
                    }
                    const handler = node["on" + event.type];
                    if (typeof handler === "function" && handler.call(node, event) === false) {
                        event.preventDefault();
                    }
                    if (event.stopped) break;
                }
            } finally {
                event.currentTarget = null;
            }
            return !event.defaultPrevented;
        }
    }

    class Element extends Node {
        get tagName() { return this.nodeName; }
        get children() { return this.childNodes.filter(node => node instanceof Element); }
        get id() { return this.getAttribute("id") ?? ""; }
        set id(value) { this.setAttribute("id", value); }
        get className() { return this.getAttribute("class") ?? ""; }
        set className(value) { this.setAttribute("class", value); }
        get value() { return this.getAttribute("value") ?? ""; }
        set value(value) { this.setAttribute("value", value); }
        get content() { return wrap(meta(this).content); }
        get shadowRoot() { return wrap(meta(this).shadow); }
        attachShadow(options) { return wrap(call("attachShadow", idOf(this), String(options?.mode))); }
        getAttribute(name) { return call("attribute", idOf(this), String(name)); }
        hasAttribute(name) { return this.getAttribute(name) !== null; }
        setAttribute(name, value) { call("setAttribute", idOf(this), String(name), String(value)); }
        removeAttribute(name) { call("removeAttribute", idOf(this), String(name)); }
        querySelector(selector) { return query(this, selector)[0] ?? null; }
        querySelectorAll(selector) { return query(this, selector); }
        click() { activate(this); }
    }

    class CanvasElement extends Element {
        getContext(_contextId) {
            // The headless engine has no rendering contexts.
            return null;
        }
    }

    class DocumentFragment extends Node {
        querySelector(selector) { return query(this, selector)[0] ?? null; }
        querySelectorAll(selector) { return query(this, selector); }
    }

    class Document extends Node {
        get URL() { return call("url"); }
        get readyState() { return "complete"; }
        get title() { return call("title"); }
        set title(value) { call("setTitle", String(value)); }
        get body() { return wrap(call("html", "body")); }
        get head() { return wrap(call("html", "head")); }
        get documentElement() { return wrap(call("html", "html")); }
        getElementById(value) { return wrap(call("byId", String(value))); }
        querySelector(selector) { return query(this, selector)[0] ?? null; }
        querySelectorAll(selector) { return query(this, selector); }
        createElement(name) { return wrap(call("newElement", String(name))); }
        createTextNode(text) { return wrap(call("newText", String(text))); }
    }

    const document = new Document(token, 0);
    wrappers.set(0, document);

    function formOwner(element) {
        if (element.hasAttribute("form")) {
            const owner = document.getElementById(element.getAttribute("form"));
            return owner?.tagName === "FORM" ? owner : null;
        }
        let owner = element.parentElement;
        while (owner && owner.tagName !== "FORM") owner = owner.parentElement;
        return owner;
    }

    function disabled(element) {
        if (element.hasAttribute("disabled")) return true;
        let child = element;
        for (let parent = element.parentElement; parent; parent = parent.parentElement) {
            if (parent.tagName === "FIELDSET" && parent.hasAttribute("disabled")
                && parent.children.find(node => node.tagName === "LEGEND") !== child) return true;
            child = parent;
        }
        return false;
    }

    function formSubmission(submitter) {
        const type = (submitter.getAttribute("type") ?? "").toLowerCase();
        if (!(submitter.tagName === "BUTTON" && !["button", "reset"].includes(type))
            && !(submitter.tagName === "INPUT" && type === "submit")) return null;
        const form = formOwner(submitter);
        if (!form) return null;
        const method = (submitter.getAttribute("formmethod") ?? form.getAttribute("method") ?? "get").toLowerCase();
        const target = (submitter.getAttribute("formtarget") ?? form.getAttribute("target") ?? "").toLowerCase();
        if (method !== "get" || !["", "_self"].includes(target)) return { unsupported: true };
        const event = new Event("submit", { bubbles: true, cancelable: true });
        event.submitter = submitter;
        if (!form.dispatchEvent(event)) return null;
        const fields = [];
        const pending = [document.documentElement];
        const append = (name, value) => fields.push([
            name.replace(/\r\n|\r|\n/g, "\r\n"), value.replace(/\r\n|\r|\n/g, "\r\n")
        ]);
        while (pending.length) {
            const control = pending.pop();
            if (!control) continue;
            pending.push(...control.children.reverse());
            if (!["INPUT", "BUTTON", "SELECT", "TEXTAREA"].includes(control.tagName)
                || formOwner(control) !== form || disabled(control)) continue;
            const name = control.getAttribute("name");
            if (!name) continue;
            const kind = (control.getAttribute("type") ?? "").toLowerCase();
            if (control === submitter) {
                append(name, control.value);
            } else if (control.tagName === "TEXTAREA") {
                append(name, control.getAttribute("value") ?? control.textContent);
            } else if (control.tagName === "SELECT") {
                const options = control.querySelectorAll("option").filter(option =>
                    !disabled(option) && !(option.parentElement?.tagName === "OPTGROUP"
                    && option.parentElement.hasAttribute("disabled")));
                const selected = options.filter(option => option.hasAttribute("selected"));
                const values = control.hasAttribute("multiple") ? selected : selected.slice(-1);
                if (!control.hasAttribute("multiple") && values.length === 0 && options.length) values.push(options[0]);
                for (const option of values) append(name, option.getAttribute("value") ?? option.textContent.trim());
            } else if (control.tagName === "INPUT" && !["button", "reset", "submit", "image", "file"].includes(kind)) {
                if (["checkbox", "radio"].includes(kind)) {
                    if (control.hasAttribute("checked")) append(name, control.getAttribute("value") ?? "on");
                } else append(name, control.value);
            }
        }
        return { action: submitter.getAttribute("formaction") ?? form.getAttribute("action") ?? "", fields };
    }

    function activate(element, submit = false) {
        if (disabled(element)
            || !element.dispatchEvent(new Event("click", { bubbles: true, cancelable: true }))) return null;
        const details = element.parentElement;
        if (element.tagName === "SUMMARY" && details?.tagName === "DETAILS"
            && details.children.find(node => node.tagName === "SUMMARY") === element) {
            if (details.hasAttribute("open")) details.removeAttribute("open");
            else details.setAttribute("open", "");
            details.dispatchEvent(new Event("toggle"));
        }
        return submit ? formSubmission(element) : null;
    }

    let nextFetch = 0;
    const requests = new Map();
    function fetchText(input, options = {}) {
        return new Promise((resolve, reject) => {
            if (typeof input !== "string" || String(options.method ?? "GET").toUpperCase() !== "GET"
                || options.body != null || options.headers != null) {
                reject(new TypeError("Only plain GET requests are supported"));
                return;
            }
            const id = ++nextFetch;
            if (!call("queueFetch", id, input)) {
                reject(new TypeError("Fetch is unavailable in this document or its request limit was reached"));
                return;
            }
            requests.set(id, { resolve, reject });
        });
    }

    function settleFetch(id, response) {
        const request = requests.get(id);
        if (!request) return;
        requests.delete(id);
        if (response === null) {
            request.reject(new TypeError("Fetch failed"));
            return;
        }
        let used = false;
        const text = async () => {
            if (used) throw new TypeError("Response body has already been read");
            used = true;
            return response.body;
        };
        request.resolve({
            status: response.status, ok: response.status >= 200 && response.status < 300,
            url: response.url, text, json: async () => parse(await text())
        });
    }

    function interact(id, text) {
        const element = wrap(id);
        if (!(element instanceof Element)) throw new TypeError("Expected an element");
        if (text === null) {
            return activate(element, true);
        }
        element.value = text;
        element.dispatchEvent(new Event("input", { bubbles: true }));
        element.dispatchEvent(new Event("change", { bubbles: true }));
        return null;
    }
    Object.defineProperties(globalThis, {
        __trueAiInput: { value: interact },
        __trueAiSettleFetch: { value: settleFetch },
        fetch: { value: fetchText },
        document: { value: document, enumerable: true },
        window: { value: globalThis },
        self: { value: globalThis },
        Event: { value: Event },
        Node: { value: Node },
        Element: { value: Element },
        Document: { value: Document },
        DocumentFragment: { value: DocumentFragment },
    });
})(globalThis.__trueAiDom);
delete globalThis.__trueAiDom;
