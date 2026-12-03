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
        click() { this.dispatchEvent(new Event("click", { bubbles: true, cancelable: true })); }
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
    function interact(id, text) {
        const element = wrap(id);
        if (!(element instanceof Element)) throw new TypeError("Expected an element");
        if (text === null) {
            element.click();
            return;
        }
        element.value = text;
        element.dispatchEvent(new Event("input", { bubbles: true }));
        element.dispatchEvent(new Event("change", { bubbles: true }));
    }
    Object.defineProperties(globalThis, {
        __trueAiInput: { value: interact },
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
