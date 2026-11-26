// Fiber equivalent of the benchmark routes.
package main

import (
	"os"
	"strconv"
	"strings"

	"github.com/gofiber/fiber/v2"
)

type newItem struct {
	Name string `json:"name"`
	Qty  int    `json:"qty"`
}

func main() {
	app := fiber.New(fiber.Config{DisableStartupMessage: true})
	app.Get("/", func(c *fiber.Ctx) error { return c.SendString("Hello, World!") })
	app.Get("/json", func(c *fiber.Ctx) error { return c.JSON(fiber.Map{"message": "Hello, World!"}) })
	app.Get("/users/:id", func(c *fiber.Ctx) error {
		id, err := strconv.ParseUint(c.Params("id"), 10, 64)
		if err != nil {
			return c.SendStatus(400)
		}
		return c.JSON(fiber.Map{"id": id, "verbose": c.Query("verbose") == "true"})
	})
	app.Post("/items", func(c *fiber.Ctx) error {
		var in newItem
		if err := c.BodyParser(&in); err != nil {
			return c.SendStatus(400)
		}
		if strings.TrimSpace(in.Name) == "" || in.Qty < 1 || in.Qty > 100 {
			return c.SendStatus(422)
		}
		return c.Status(201).JSON(fiber.Map{"id": 1, "name": in.Name, "qty": in.Qty})
	})
	port := os.Getenv("PORT")
	if port == "" {
		port = "8080"
	}
	if err := app.Listen("127.0.0.1:" + port); err != nil {
		panic(err)
	}
}
