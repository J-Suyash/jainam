// Variable-height receipt. Width is paper width, not printer-dot width.
#import "common.typ": *
#let paper-width = float(sys.inputs.at("thermal-width",
  default: str(business.thermal.at("width-mm")))) * 1mm
#let margin = business.thermal.at("margin-mm") * 1mm
#assert(paper-width >= 50mm and paper-width <= 110mm,
  message: "Thermal paper width must be between 50 and 110 mm.")
#assert(margin >= 0mm and margin * 2 < paper-width - 35mm,
  message: "Thermal margins leave too little room for the receipt.")
#let narrow = paper-width < 70mm
#set document(title: business.name + " | " + invoice.number,
  author: business.name, date: none)
#set page(width: paper-width, height: auto,
  margin: (x: margin, top: 4mm, bottom: 5mm))
#set text(font: "Fira Sans", size: if narrow { 8pt } else { 9pt },
  fill: black, lang: "en", top-edge: "ascender", bottom-edge: "descender")
#set par(leading: 0.5em, spacing: 0pt)
#let separator() = {
  v(2mm)
  line(length: 100%, stroke: 0.6pt + black)
  v(2mm)
}
#let receipt-row(label, value, bold: false) = grid(
  columns: (1fr, auto), column-gutter: 2mm,
  if bold { strong(label) } else { label },
  if bold { strong(value) } else { value },
)

#align(center)[
  #if field(business, "logo") != "" {
    image(business.logo, width: if narrow { 37mm } else { 46mm },
      alt: business.name + " logo")
  } else {
    text(size: 14pt, weight: "bold", business.name)
  }
  #v(2mm)
  #address(business.address)
  #if field(business, "phone") != "" [\ Phone: #business.phone]
  #if field(business, "legal-name") != "" [\ #business.legal-name]
  #if field(business, "gstin") != "" [\ GSTIN: #business.gstin]
]

#separator()
#align(center)[
  #text(size: 11pt, weight: "bold", invoice.title)
  #if review-mode [
    \ #text(size: 8pt, weight: "bold")[#review-label]
  ]
]
#v(2mm)
#receipt-row([Invoice], strong(invoice.number))
#v(1mm)
#receipt-row([Date], [#invoice.date])
#if field(invoice, "time") != "" [
  #v(1mm)
  #receipt-row([Time], invoice.time)
]
#if field(invoice, "copy-label") != "" [
  #v(1mm)
  #receipt-row([Copy], invoice.at("copy-label"))
]
#separator()
#strong(customer-name)
#if field(customer, "address", fallback: ()).len() > 0 [
  \ #address(customer.address)
]
#if field(customer, "phone") != "" [\ Phone: #customer.phone]
#if field(customer, "gstin") != "" [\ GSTIN: #customer.gstin]
#separator()
#receipt-row([*ITEM / QTY / NET RATE*], [*AMOUNT*])
#v(2mm)

#for item in invoice.items [
  #block(breakable: false)[
    #description(item, compact: true)
    #v(1mm)
    #if narrow [
      #item.quantity · #money(item.rate)
      #v(0.8mm)
      #receipt-row([Line amount], strong(money(item.amount)))
    ] else [
      #grid(columns: (1fr, auto), column-gutter: 2mm,
        [#item.quantity · #money(item.rate)],
        strong(money(item.amount)),
      )
    ]
    #if show-mrp and field(item, "mrp") != "" [
      #v(0.7mm)
      #text(size: 7pt)[MRP #money(item.mrp)]
    ]
  ]
  #v(2.5mm)
]

#separator()
#if field(invoice, "quantity-total") != "" [
  #receipt-row([Total quantity], invoice.at("quantity-total"))
  #v(1.5mm)
]
#for row in field(invoice, "summary-rows", fallback: ()) [
  #receipt-row(row.label, money(row.amount))
  #v(1.5mm)
]
#v(1mm)
#set text(size: if narrow { 11pt } else { 13pt })
#receipt-row([TOTAL], money(invoice.total), bold: true)
#set text(size: if narrow { 8pt } else { 9pt })
#v(2mm)
#if draft-mode [
  #strong[Settlement pending]
  \ Payments and balance not asserted.
] else [
  #receipt-row([Paid], money(invoice.paid))
  #v(1.5mm)
  #receipt-row([Balance due], money(invoice.balance), bold: true)
]

#if field(invoice, "amount-in-words") != "" [
  #v(3mm)
  #text(size: 8pt, invoice.at("amount-in-words"))
]
#if field(invoice, "payments", fallback: ()).len() > 0 [
  #separator()
  #strong[PAYMENT DETAILS]
  #v(1.5mm)
  #for payment in invoice.payments [
    #receipt-row(payment.method, money(payment.amount))
    #if field(payment, "reference") != "" [
      \ #text(size: 7pt)[Ref: #payment.reference]
    ]
    #v(1.5mm)
  ]
]
#if field(invoice, "tax-summary", fallback: ()).len() > 0 [
  #separator()
  #strong[TAX INCLUDED IN TOTAL]
  #v(1.5mm)
  #for row in invoice.at("tax-summary") [
    #receipt-row(row.label, money(row.amount))
    #v(1.5mm)
  ]
]
#if field(invoice, "tax-note") != "" [
  #v(1.5mm)
  #text(size: 7pt, invoice.at("tax-note"))
]
#separator()
#if field(invoice, "note") != "" [
  #text(size: 7pt, invoice.note)
  #v(2mm)
]
#for term in field(business, "terms", fallback: ()) [
  #text(size: 7pt, term)\
]
#align(center)[
  #strong(business.at("thank-you"))
  #if review-mode [
    \ #text(size: 7pt)[Review copy only; issuance remains disabled.]
  ]
]
