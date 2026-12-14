// Shared presentation helpers. No money parsing, arithmetic, tax calculation,
// inventory changes, or payment posting belongs in these templates.
#let business = json(sys.inputs.at("business", default: "business.json"))
#let invoice = json(sys.inputs.at("invoice", default: "sample-invoice.json"))

#assert(business.at("schema-version", default: 0) == 1,
  message: "Expected business schema-version 1.")
#assert(invoice.at("schema-version", default: 0) == 1,
  message: "Expected invoice schema-version 1.")
#assert(invoice.items.len() > 0, message: "An invoice needs at least one item.")

#for key in ("number", "date", "total", "paid", "balance", "currency") {
  assert(type(invoice.at(key, default: none)) == str,
    message: "Invoice field '" + key + "' must be a display string.")
}
#for item in invoice.items {
  for key in ("description", "quantity", "rate", "amount") {
    assert(type(item.at(key, default: none)) == str,
      message: "Item field '" + key + "' must be a display string.")
  }
}

// Missing/null optional fields are hidden, rather than printed as 'null'.
#let field(record, key, fallback: "") = {
  let value = record.at(key, default: fallback)
  if value == none { fallback } else { value }
}
#let customer = field(invoice, "customer", fallback: (:))
#let customer-name = {
  let name = field(customer, "name")
  if name == "" { "Walk-in customer" } else { name }
}
#let show-mrp = field(invoice, "show-mrp", fallback: false)
#let draft-mode = invoice.at("draft", default: false)
#let review-label = if draft-mode { "DRAFT — SAMPLE — NOT FOR ISSUE" } else { "SAMPLE — NOT FOR ISSUE" }
#let review-mode = not business.at("confirmed", default: false) or invoice.at("sample", default: true)
#let ink = rgb("202124")
#let muted = rgb("63666B")
#let rule = rgb("D8DADD")
#let accent = rgb(business.at("accent", default: "A32124"))

#let money(value) = box[#invoice.currency#h(1.5pt)#value]
#let small-label(body) = text(size: 7.5pt, weight: "bold", fill: muted, body)
#let address(lines) = {
  for (index, value) in lines.enumerate() {
    if index > 0 { linebreak() }
    value
  }
}
#let description(item, compact: false) = [
  #item.description
  #if field(item, "hsn") != "" {
    linebreak()
    text(size: if compact { 7pt } else { 7.5pt }, [HSN: #item.hsn])
  }
  #if field(item, "note") != "" {
    linebreak()
    text(size: if compact { 7pt } else { 7.5pt }, field(item, "note"))
  }
]
#let summary-pairs(rows) = rows.map(row => ([#row.label], [#row.amount])).flatten()
