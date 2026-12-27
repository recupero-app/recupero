// The little of the DOM that the UI's scripts use, so that they can be
// tested with Node.js alone. Selectors are limited to what the scripts ask
// for: tags, classes and attributes, without combinators.
'use strict';

function parse(selector) {
	return selector.split(',').map((part) => {
		const s = part.trim();
		return {
			tag: (/^[a-z][a-z0-9]*/i.exec(s) || [''])[0],
			classes: Array.from(s.replace(/\[[^\]]*\]/g, '').matchAll(/\.([\w-]+)/g), (m) => m[1]),
			attrs: Array.from(s.matchAll(/\[([\w-]+)(?:="?([^"\]]*)"?)?\]/g), (m) => [m[1], m[2]]),
		};
	});
}

class Element {
	constructor(tag) {
		this.tagName = tag.toUpperCase();
		this.parentNode = null;
		this.children = [];
		this.attributes = {};
		this.listeners = {};
		this.className = '';
		this.value = '';
		this.checked = false;
		this.hidden = false;
		this.disabled = false;
		this.style = {};
		this.ownText = '';
		this.classList = {
			add: (...names) => {
				this.className = this.className.split(' ').concat(names).filter(Boolean).join(' ');
			},
			contains: (name) => this.className.split(' ').includes(name),
		};
	}

	setAttribute(name, value) {
		this.attributes[name] = String(value);
		if (name === 'value' || name === 'type' || name === 'id') this[name] = String(value);
		if (name === 'hidden' || name === 'disabled' || name === 'checked') this[name] = true;
	}

	getAttribute(name) {
		return name in this.attributes ? this.attributes[name] : null;
	}

	removeAttribute(name) {
		delete this.attributes[name];
	}

	get textContent() {
		return this.ownText + this.children.map((c) => c.textContent).join('');
	}

	set textContent(text) {
		this.children = [];
		this.ownText = String(text);
	}

	get firstChild() {
		return this.children[0] || null;
	}

	get isConnected() {
		return true;
	}

	adopt(nodes) {
		return nodes.map((node) => {
			const child = typeof node === 'string' ? new Text(node) : node;
			if (child.parentNode) child.remove();
			child.parentNode = this;
			return child;
		});
	}

	appendChild(node) {
		this.children.push(...this.adopt([node]));
		return node;
	}

	append(...nodes) {
		this.children.push(...this.adopt(nodes));
	}

	replaceChildren(...nodes) {
		this.children.forEach((c) => {
			c.parentNode = null;
		});
		this.children = [];
		this.ownText = '';
		this.append(...nodes);
	}

	insert(nodes, offset) {
		const parent = this.parentNode;
		const added = parent.adopt(nodes);
		parent.children.splice(parent.children.indexOf(this) + offset, 0, ...added);
	}

	before(...nodes) {
		this.insert(nodes, 0);
	}

	after(...nodes) {
		this.insert(nodes, 1);
	}

	remove() {
		if (!this.parentNode) return;
		this.parentNode.children.splice(this.parentNode.children.indexOf(this), 1);
		this.parentNode = null;
	}

	matches(selector) {
		return parse(selector).some(
			(s) =>
				(!s.tag || s.tag.toUpperCase() === this.tagName) &&
				s.classes.every((c) => this.classList.contains(c)) &&
				s.attrs.every(([name, value]) => {
					const actual = name in this.attributes ? this.attributes[name] : this[name];
					return actual !== undefined && (value === undefined || String(actual) === value);
				}),
		);
	}

	closest(selector) {
		for (let node = this; node; node = node.parentNode) {
			if (node.matches(selector)) return node;
		}
		return null;
	}

	querySelectorAll(selector) {
		return this.children.flatMap((c) =>
			c instanceof Text ? [] : (c.matches(selector) ? [c] : []).concat(c.querySelectorAll(selector)),
		);
	}

	querySelector(selector) {
		return this.querySelectorAll(selector)[0] || null;
	}

	addEventListener(type, listener) {
		this.listeners[type] = this.listeners[type] || [];
		this.listeners[type].push(listener);
	}

	removeEventListener(type, listener) {
		this.listeners[type] = (this.listeners[type] || []).filter((l) => l !== listener);
	}

	/* Calls the listeners of this element only; `init` adds to the event. */
	fire(type, init) {
		const event = Object.assign({ type: type, target: this, preventDefault() {}, stopPropagation() {} }, init);
		return (this.listeners[type] || []).slice().map((l) => l(event));
	}

	click() {
		if (!this.disabled) this.fire('click');
	}

	focus() {}

	scrollIntoView() {}
}

class Text {
	constructor(text) {
		this.parentNode = null;
		this.textContent = String(text);
	}

	remove() {
		Element.prototype.remove.call(this);
	}
}

function createDocument() {
	const document = new Element('#document');
	document.documentElement = { dataset: {} };
	document.currentScript = null;
	document.createElement = (tag) => new Element(tag);
	document.createElementNS = (_ns, tag) => new Element(tag);
	document.createTextNode = (text) => new Text(text);
	document.getElementById = (id) => document.querySelector('[id="' + id + '"]');
	document.dispatchEvent = (event) => document.fire(event.type, event);
	return document;
}

module.exports = { Element, createDocument };
