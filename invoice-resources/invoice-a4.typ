// Open this file in the Typst web editor, or compile it locally.
#import "common.typ": *
#set document(title: business.name + " | " + invoice.number,
  author: business.name, date: none)
#set text(font: "Fira Sans", size: 9.5pt, fill: ink, lang: "en",
  top-edge: "ascender", bottom-edge: "descender")
#set par(leading: 0.55em, spacing: 0pt)
#set page(
  paper: "a4",
  margin: (x: 14mm, top: 13mm, bottom: 16mm),
  footer: context [
    #line(length: 100%, stroke: 0.5pt + rule)
    #v(2mm)
    #set text(size: 7pt, fill: muted)
    #grid(columns: (1fr, auto), gutter: 4mm,
      [#business.name · #invoice.number#if review-mode [ · #if draft-mode [DRAFT / SAMPLE] else [SAMPLE]]],
      [Page #counter(page).display("1 / 1", both: true)],
    )
  ],
)

#grid(columns: (1.3fr, 1fr), column-gutter: 10mm,
  [
    #if field(business, "logo") != "" {
      image(business.logo, width: 47mm, alt: business.name + " logo")
    } else {
      text(size: 20pt, weight: "bold", business.name)
    }
    #v(3mm)
    #address(business.address)
    #if field(business, "phone") != "" [\ Phone: #business.phone]
    #if field(business, "email") != "" [\ #business.email]
    #if field(business, "legal-name") != "" [\ #business.legal-name]
    #if field(business, "gstin") != "" [\ *GSTIN:* #business.gstin]
  ],
  align(right)[
    #text(size: 22pt, weight: "bold", invoice.title)
    #v(2.5mm)
    #text(size: 11pt, weight: "bold", invoice.number)
    #v(4mm)
    #invoice.date#if field(invoice, "time") != "" [ · #invoice.time]
    #if field(invoice, "copy-label") != "" [\ #invoice.at("copy-label")]
  ],
)

#v(5mm)
#line(length: 100%, stroke: 1.5pt + accent)
#v(4mm)

#if review-mode {
  block(width: 100%, fill: rgb("FAF0F0"), inset: (x: 3mm, y: 2mm))[
    #text(size: 8pt, weight: "bold", fill: accent)[#review-label]
    #h(3mm)
    #text(size: 8pt)[Review copy only; issuance remains disabled.]
  ]
  v(4mm)
}

#block(breakable: false)[
  #small-label[ BILL TO ]
  #v(1.5mm)
  #text(size: 12pt, weight: "bold", customer-name)
  #if field(customer, "address", fallback: ()).len() > 0 [
    \ #address(customer.address)
  ]
  #if field(customer, "phone") != "" [\ Phone: #customer.phone]
  #if field(customer, "gstin") != "" [\ GSTIN: #customer.gstin]
]

#v(6mm)
#let item-cells(pair) = {
  let (index, item) = pair
  let cells = (
    [#(index + 1)], description(item), [#item.quantity],
  )
  if show-mrp { cells += ([#field(item, "mrp", fallback: "—")],) }
  cells + ([#item.rate], [#strong(item.amount)])
}
#let headings = ([*No.*], [*Description of goods*], [*Qty*])
#if show-mrp { headings += ([*MRP*],) }
#let headings = headings + ([*Net rate*], [*Amount*])
#set table.cell(breakable: false)
#table(
  columns: if show-mrp {
    (8mm, 1fr, 13mm, 20mm, 23mm, 26mm)
  } else {
    (8mm, 1fr, 13mm, 23mm, 26mm)
  },
  align: (x, _) => if x < 2 { left } else { right },
  inset: (x: 2mm, y: 3mm),
  stroke: (top: none, left: none, right: none, bottom: 0.45pt + rule),
  fill: (_, y) => if y == 0 { rgb("F0F1F2") } else { none },
  table.header(..headings),
  ..invoice.items.enumerate().map(item-cells).flatten(),
)
#v(2mm)
#grid(columns: (1fr, auto),
  text(size: 8pt, fill: muted)[All amounts in #invoice.currency.#if show-mrp [ MRP is reference only.]],
  if field(invoice, "quantity-total") != "" {
    text(size: 8pt)[*Total quantity:* #invoice.at("quantity-total")]
  },
)

#v(6mm)
#block(breakable: false)[
  #grid(columns: (1fr, 69mm), column-gutter: 12mm,
    [
      #if field(invoice, "amount-in-words") != "" [
        #small-label[ AMOUNT IN WORDS ]
        #v(1.5mm)
        #invoice.at("amount-in-words")
        #v(5mm)
      ]
      #if field(invoice, "payments", fallback: ()).len() > 0 [
        #small-label[ PAYMENT DETAILS ]
        #v(1.5mm)
        #for payment in invoice.payments [
          #block[
            #grid(columns: (1fr, auto), gutter: 3mm,
              [#payment.method], money(payment.amount))
            #if field(payment, "reference") != "" [
              #v(1mm)
              #text(size: 7pt, fill: muted)[Ref: #payment.reference]
            ]
          ]
          #v(2mm)
        ]
      ]
    ],
    [
      #table(columns: (1fr, auto), align: (left, right),
        inset: (x: 0pt, y: 1.6mm), stroke: none,
        ..summary-pairs(field(invoice, "summary-rows", fallback: ())),
      )
      #v(2mm)
      #block(width: 100%, inset: (x: 3mm, y: 3mm), fill: rgb("F0F1F2"))[
        #grid(columns: (1fr, auto), align: (left, right),
          text(size: 11pt, weight: "bold")[TOTAL],
          text(size: 15pt, weight: "bold", money(invoice.total)),
        )
      ]
      #v(2mm)
      #if draft-mode [
        #text(size: 8pt, weight: "bold")[Settlement pending — payments and balance not asserted.]
      ] else {
        table(columns: (1fr, auto), align: (left, right),
          inset: (x: 0pt, y: 1.7mm), stroke: none,
          [Paid], money(invoice.paid),
          [*Balance due*], strong(money(invoice.balance)),
        )
      }
    ],
  )
]

#if field(invoice, "tax-summary", fallback: ()).len() > 0 [
  #v(6mm)
  #block(breakable: false)[
    #small-label[ TAX BREAKDOWN · INCLUDED IN THE TOTAL ABOVE ]
    #v(1.5mm)
    #table(columns: (1fr, auto), align: (left, right),
      inset: (x: 0pt, y: 1.5mm), stroke: none,
      ..summary-pairs(invoice.at("tax-summary")),
    )
  ]
]
#if field(invoice, "tax-note") != "" [
  #v(2mm)
  #text(size: 8pt, invoice.at("tax-note"))
]

#v(7mm)
#block(breakable: false)[
  #line(length: 100%, stroke: 0.5pt + rule)
  #v(3mm)
  #grid(columns: (1fr, 55mm), column-gutter: 10mm,
    [
      #if field(invoice, "note") != "" [
        #text(size: 8pt, fill: muted, invoice.note)
        #v(2mm)
      ]
      #if field(business, "terms", fallback: ()).len() > 0 [
        #small-label[ TERMS ]
        #v(1.5mm)
        #for term in business.terms [#text(size: 8pt, term)\ ]
        #v(2mm)
      ]
      #text(size: 9pt, weight: "bold", business.at("thank-you"))
    ],
    align(right)[
      #text(size: 9pt)[For #business.name]
      #v(12mm)
      #text(size: 8pt, field(business, "signature-label"))
    ],
  )
]
